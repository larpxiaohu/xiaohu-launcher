// 34fb51b8a0312e82, compute: Temporal GI reprojection & accumulation (diffuse, specular, translucent, half-res RGB565).
// Runs every frame in 23/24 windows (0.207 ms avg / 0.318 ms max).
//
// Interface (matches translation 1:1):
// - b0, space0: UserData (8 dwords): ud[1].x = tab0, ud[1].y = tab1
// - t252, space1: descriptor table slot lists
// - t253, space1: per-slot raw buffer view byte shifts
// - s0, s1, space0: immediate static samplers
// - ResourceDescriptorHeap: CBVs, raw SRVs, Texture2D<float4>, Texture2D<uint4> via tab0 / tab1
// - RWTexture2D<float4> outputs through the same lists
//
// Optimizations vs translated DXIL (2,110 IR insts, 83 raw loads, 155 selects, 98 branches):
// - Native [WaveSize(32)] [numthreads(8, 4, 1)] (1 exact Ampere wave per thread group).
// - `open_views` opens every view once at the start, one list word a view.
// - Vectorizes all 4 bilateral reprojection taps into branchless float4 SIMD + single uniform normal check.
// - Skips 5 history/AO texture gathers + HDR blend when disoccluded (wSum <= 0).
// - Replaces branchy gather/shift/surface-class logic with branchless select+dot4.
// - Eliminates redundant CBV/raw/texture re-loads (cbMain+32 4x->1x, cbMain+256 5x->1x,
//   prevExp 3x->1x, cbTonemap+672 3x->1x, expLut/cbTonemap+144 2x->1x).
// - Unifies early-clear path and lazily skips view-ray alignment math unless specular/translucent blends.
//
// From NOTICE#04 (skuza, GPL-3.0-or-later), its bindings by nerofrizzy (NOTICE#18). There the views are bound in
// the root signature; here `open_views` takes each from the descriptor heap by the title's table lists,
// as a translated program does.
// The reflection history's sign test is Xiaohu Native's (`emit/lower/reflection_color.rs`).

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0)
{
    uint4 ud[2];
};

// With XIAOHU_NATIVE_PACK_TABLES (the native renderer's pack): the views, constants and raw buffers at the registers `34fb51b8a0312e82.compute.tabled`
// names, bound by the root signature; the words of how early a raw view begins are in a user-data dword, two bits each. Of three outputs only one or
// two are there in a frame, so those stay in the heap, by table 1's list.
#ifdef XIAOHU_NATIVE_PACK_TABLES
cbuffer Main : register(b128, space1) { uint4 cbMain_d_rows[33]; };
uint4 cbMain_d(uint i) { return cbMain_d_rows[i]; }
cbuffer Tonemap : register(b129, space1) { uint4 cbTonemap_d_rows[43]; };
uint4 cbTonemap_d(uint i) { return cbTonemap_d_rows[i]; }
cbuffer Tile : register(b130, space1) { uint4 cbTile_d_rows[158]; };
uint4 cbTile_d(uint i) { return cbTile_d_rows[i]; }
cbuffer PrevVP : register(b131, space1) { uint4 cbPrevVP_d_rows[30]; };
uint4 cbPrevVP_d(uint i) { return cbPrevVP_d_rows[i]; }

ByteAddressBuffer camBuf : register(t128, space1);
ByteAddressBuffer prevExpBuf : register(t129, space1);
ByteAddressBuffer expBuf : register(t130, space1);
// Whether the points whose x and y make an odd sum have no light of this frame (`XIAOHU_NATIVE_GI_HALF_GATHER`).
#define HALVES (ud[1].w != 0u)
uint begins_early(uint k) { return ((ud[1].z >> (2u * k)) & 3u) << 2u; }
#define camBuf_shift begins_early(0u)
#define prevExpBuf_shift begins_early(1u)
#define expBuf_shift begins_early(2u)

Texture2D<float4> prevSpecTex : register(t0, space2);
Texture2D<float4> prevDiffTex : register(t1, space2);
Texture2D<float4> prevTransTex : register(t2, space2);
Texture2D<float4> expLutTex : register(t3, space2);
Texture2D<float4> halfDepthAoTex : register(t4, space2);
Texture2D<float4> prevNormTex : register(t5, space2);
Texture2D<uint4> tileMaskTex : register(t6, space2);
Texture2D<uint4> gbufMatTex : register(t7, space2);
Texture2D<float4> mvTex : register(t8, space2);
Texture2D<float4> depthTex : register(t9, space2);
Texture2D<float4> prevDepthTex : register(t10, space2);
Texture2D<float4> gbufNormTex : register(t11, space2);
Texture2D<float4> curTransTex : register(t12, space2);
Texture2D<float4> prevMetaTex : register(t13, space2);
Texture2D<uint4> gbufRoughTex : register(t14, space2);
Texture2D<uint4> giFlagsTex : register(t15, space2);
Texture2D<uint4> prevHalfTex : register(t16, space2);
Texture2D<float4> curSpecTex : register(t17, space2);
Texture2D<uint4> curHalfTex : register(t18, space2);
Texture2D<float4> curDiffTex : register(t19, space2);
RWTexture2D<float4> uavTab1_640 : register(u0, space2);
RWTexture2D<float4> uavTab1_672 : register(u1, space2);
RWTexture2D<float4> uavTab1_512 : register(u2, space2);
RWTexture2D<float4> uavTab1_576 : register(u3, space2);
RWTexture2D<float4> uavTab1_544 : register(u4, space2);
RWTexture2D<float4> uavTab1_608 : register(u5, space2);
RWTexture2D<float4> uavTab1_768 : register(u6, space2);
RWTexture2D<float4> uavTab1_800 : register(u7, space2);

ByteAddressBuffer t_tables : register(t252, space1);
RWTexture2D<float4> listed(uint b)
{
    RWTexture2D<float4> r = ResourceDescriptorHeap[t_tables.Load(((ud[1].y + b) >> 5u) << 2u) & 0x0fffffffu];
    return r;
}
#define uavTab1_704 listed(704u)
#define uavTab1_736 listed(736u)
#define uavTab1_832 listed(832u)
void open_views() {}
#else
#define HALVES false

static ByteAddressBuffer cbMain_d_view; static uint cbMain_d_at;
uint4 cbMain_d(uint i) { return cbMain_d_view.Load4(cbMain_d_at + (i << 4u)); }

static ByteAddressBuffer cbTile_d_view; static uint cbTile_d_at;
uint4 cbTile_d(uint i) { return cbTile_d_view.Load4(cbTile_d_at + (i << 4u)); }

static ByteAddressBuffer cbPrevVP_d_view; static uint cbPrevVP_d_at;
uint4 cbPrevVP_d(uint i) { return cbPrevVP_d_view.Load4(cbPrevVP_d_at + (i << 4u)); }

static ByteAddressBuffer cbTonemap_d_view; static uint cbTonemap_d_at;
uint4 cbTonemap_d(uint i) { return cbTonemap_d_view.Load4(cbTonemap_d_at + (i << 4u)); }

static ByteAddressBuffer camBuf; static uint camBuf_shift;
static ByteAddressBuffer expBuf; static uint expBuf_shift;
static ByteAddressBuffer prevExpBuf; static uint prevExpBuf_shift;

static Texture2D<float4> depthTex;
static Texture2D<uint4> tileMaskTex;
static Texture2D<float4> gbufNormTex;
static Texture2D<uint4> gbufRoughTex;
static Texture2D<float4> curDiffTex;
static Texture2D<uint4> gbufMatTex;
static Texture2D<float4> mvTex;
static Texture2D<float4> prevDepthTex;
static Texture2D<float4> prevNormTex;
static Texture2D<float4> prevMetaTex;
static Texture2D<float4> prevDiffTex;
static Texture2D<float4> halfDepthAoTex;
static Texture2D<uint4> giFlagsTex;
static Texture2D<float4> expLutTex;
static Texture2D<float4> curSpecTex;
static Texture2D<float4> prevSpecTex;
static Texture2D<float4> curTransTex;
static Texture2D<float4> prevTransTex;
static Texture2D<uint4> curHalfTex;
static Texture2D<uint4> prevHalfTex;

// Output textures, one per entry of table 1 the program stores to (uavTab1_<byte offset of the entry>).
static RWTexture2D<float4> uavTab1_512;
static RWTexture2D<float4> uavTab1_544;
static RWTexture2D<float4> uavTab1_576;
static RWTexture2D<float4> uavTab1_608;
static RWTexture2D<float4> uavTab1_640;
static RWTexture2D<float4> uavTab1_672;
static RWTexture2D<float4> uavTab1_704;
static RWTexture2D<float4> uavTab1_736;
static RWTexture2D<float4> uavTab1_768;
static RWTexture2D<float4> uavTab1_800;
static RWTexture2D<float4> uavTab1_832;

ByteAddressBuffer t_tables : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);

uint list_word(uint t, uint b) { return t_tables.Load((((t == 0u ? ud[1].x : ud[1].y) + b) >> 5u) << 2u); }

void open_cbv(uint e, out ByteAddressBuffer view, out uint at)
{
    bool placed = (e >> 31u) != 0u;
    ByteAddressBuffer r = ResourceDescriptorHeap[min(placed ? HEAP_VIEW_SLOT : e, NULL_SLOT)];
    view = r;
    at = placed ? (e << 4u) : 0u;
}

void open_views()
{
    open_cbv(list_word(1u, 896u), cbMain_d_view, cbMain_d_at);
    open_cbv(list_word(0u, 3936u), cbTile_d_view, cbTile_d_at);
    open_cbv(list_word(1u, 864u), cbPrevVP_d_view, cbPrevVP_d_at);
    open_cbv(list_word(0u, 3840u), cbTonemap_d_view, cbTonemap_d_at);
    { uint e = list_word(1u, 0u); ByteAddressBuffer r = ResourceDescriptorHeap[min(e, NULL_SLOT)]; camBuf = r; camBuf_shift = view_shifts.Load(min(e, 2097151u) << 2u); }
    { uint e = list_word(0u, 736u); ByteAddressBuffer r = ResourceDescriptorHeap[min(e, NULL_SLOT)]; expBuf = r; expBuf_shift = view_shifts.Load(min(e, 2097151u) << 2u); }
    { uint e = list_word(0u, 1216u); ByteAddressBuffer r = ResourceDescriptorHeap[min(e, NULL_SLOT)]; prevExpBuf = r; prevExpBuf_shift = view_shifts.Load(min(e, 2097151u) << 2u); }
    { Texture2D<float4> r = ResourceDescriptorHeap[min(list_word(0u, 2752u), NULL_SLOT)]; depthTex = r; }
    { Texture2D<uint4> r = ResourceDescriptorHeap[min(list_word(0u, 1792u), NULL_SLOT)]; tileMaskTex = r; }
    { Texture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 64u), NULL_SLOT)]; gbufNormTex = r; }
    { Texture2D<uint4> r = ResourceDescriptorHeap[min(list_word(1u, 192u), NULL_SLOT)]; gbufRoughTex = r; }
    { Texture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 480u), NULL_SLOT)]; curDiffTex = r; }
    { Texture2D<uint4> r = ResourceDescriptorHeap[min(list_word(0u, 1856u), NULL_SLOT)]; gbufMatTex = r; }
    { Texture2D<float4> r = ResourceDescriptorHeap[min(list_word(0u, 2080u), NULL_SLOT)]; mvTex = r; }
    { Texture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 32u), NULL_SLOT)]; prevDepthTex = r; }
    { Texture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 448u), NULL_SLOT)]; prevNormTex = r; }
    { Texture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 128u), NULL_SLOT)]; prevMetaTex = r; }
    { Texture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 288u), NULL_SLOT)]; prevDiffTex = r; }
    { Texture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 224u), NULL_SLOT)]; halfDepthAoTex = r; }
    { Texture2D<uint4> r = ResourceDescriptorHeap[min(list_word(1u, 256u), NULL_SLOT)]; giFlagsTex = r; }
    { Texture2D<float4> r = ResourceDescriptorHeap[min(list_word(0u, 2560u), NULL_SLOT)]; expLutTex = r; }
    { Texture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 352u), NULL_SLOT)]; curSpecTex = r; }
    { Texture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 160u), NULL_SLOT)]; prevSpecTex = r; }
    { Texture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 96u), NULL_SLOT)]; curTransTex = r; }
    { Texture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 416u), NULL_SLOT)]; prevTransTex = r; }
    { Texture2D<uint4> r = ResourceDescriptorHeap[min(list_word(1u, 384u), NULL_SLOT)]; curHalfTex = r; }
    { Texture2D<uint4> r = ResourceDescriptorHeap[min(list_word(1u, 320u), NULL_SLOT)]; prevHalfTex = r; }
    { RWTexture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 512u), NULL_SLOT)]; uavTab1_512 = r; }
    { RWTexture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 544u), NULL_SLOT)]; uavTab1_544 = r; }
    { RWTexture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 576u), NULL_SLOT)]; uavTab1_576 = r; }
    { RWTexture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 608u), NULL_SLOT)]; uavTab1_608 = r; }
    { RWTexture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 640u), NULL_SLOT)]; uavTab1_640 = r; }
    { RWTexture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 672u), NULL_SLOT)]; uavTab1_672 = r; }
    { RWTexture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 704u), NULL_SLOT)]; uavTab1_704 = r; }
    { RWTexture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 736u), NULL_SLOT)]; uavTab1_736 = r; }
    { RWTexture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 768u), NULL_SLOT)]; uavTab1_768 = r; }
    { RWTexture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 800u), NULL_SLOT)]; uavTab1_800 = r; }
    { RWTexture2D<float4> r = ResourceDescriptorHeap[min(list_word(1u, 832u), NULL_SLOT)]; uavTab1_832 = r; }
}
#endif


SamplerState s0 : register(s0, space0);
SamplerState s1 : register(s1, space0);


static const float3 LUMA_WEIGHTS = float3(0.212500006f, 0.715399981f, 0.0720999986f);

uint srv_bias(uint idx)
{ if (idx == 0u) return camBuf_shift; if (idx == 1u) return expBuf_shift; if (idx == 2u) return prevExpBuf_shift; return 0u; }

uint table_word_at(uint table_dw_base, uint entry_byte_off)
{
    return t_tables.Load(table_dw_base + (entry_byte_off >> 3u));
}

float3 decode_oct(float2 e)
{
    float nz = 1.0f - abs(e.x) - abs(e.y);
    float t  = saturate(-nz);
    float2 xy = e + select(e >= 0.0f, -t, t);
    return normalize(float3(xy, nz));
}

float2 encode_oct_unorm(float3 n)
{
    float invL1 = 1.0f / (abs(n.x) + abs(n.y) + abs(n.z));
    float2 oct = n.xy * invL1;
    float negZ = saturate(-n.z * invL1);
    oct += select(oct >= 0.0f, negZ, -negZ);
    return oct * 0.5f + 0.5f;
}

uint pack_rgb9e5(float3 rgb)
{
    float3 c = min(max(rgb, 0.0f), 65408.0f);
    float maxC = max(1.52587891e-05f, max(c.x, max(c.y, c.z)));
    uint e = (asuint(maxC) + 125845504u) & 2139095040u;
    float bias = asfloat(e);
    uint r = asuint(bias + c.x) & 511u;
    uint g = asuint(bias + c.y);
    uint b = asuint(bias + c.z);
    return ((e << 4u) + 268435456u) | (b << 18u) | (g << 9u) | r;
}

float3 tonemap_fwd(float3 c, float s)
{
    return c / mad(s, dot(c, LUMA_WEIGHTS), 1.0f);
}

float3 tonemap_inv(float3 c, float s)
{
    return c / mad(-dot(c, LUMA_WEIGHTS), s, 1.0f);
}

float3 weighted_gather_rgb(float4 w, float4 gR, float4 gG, float4 gB)
{
    bool4 pos = (w > 0.0f);
    return float3(
        dot(select(pos, gR, 0.0f), w),
        dot(select(pos, gG, 0.0f), w),
        dot(select(pos, gB, 0.0f), w));
}

#include "light_nearby.hlsli"
// With XIAOHU_NATIVE_YOUNG_LIGHT: a program that stands in for this one (`render/young_light.rs`). The pack's is made without.
#ifdef XIAOHU_NATIVE_YOUNG_LIGHT
#include "light_young.hlsli"
#endif

[WaveSize(32)]
[numthreads(8, 4, 1)]
void main(uint3 dtid : SV_DispatchThreadID)
{
    open_views();
    const uint2 pix = dtid.xy;
    const float2 pixF = float2(pix);
    const uint t1Base = (ud[1].y >> 5u) << 2u;

    // 1. Load main CBV and screen-bounds early-out.
    float4 screenParams = asfloat(cbMain_d(1));
    float2 maxCoord = screenParams.xy - 1.0f;
    if ((pixF.x > maxCoord.x) | (pixF.y > maxCoord.y))
    {
        return;
    }

    uint4 cbMain32 = cbMain_d(2);
    const uint enableReproj = cbMain32.x;
    const uint packFlag     = cbMain32.w;

    const uint camBias = srv_bias(0u);

    // 2. Depth == 0 or optional 16x16 tile skip mask -> unified early clear.
    float depth = depthTex.Load(int3(pix, 0)).x;
    bool doClear = (depth == 0.0f);
    bool someTilesOut = false;
    if (!doClear)
    {
        uint2 tileEnable = cbTile_d(157).zw; // +2512 .zw
        if ((tileEnable.x != 0u) & (tileEnable.y != 0u))
        {
            someTilesOut = true;
            doClear = (tileMaskTex.Load(int3(pix >> 4u, 0)).x != 0u);
        }
    }

    if (doClear)
    {
        if (packFlag != 0u)
        {
            RWTexture2D<float4> outDiffP = uavTab1_736;
            RWTexture2D<float4> outSpecP = uavTab1_640;
            outDiffP[pix] = 0.0f;
            outSpecP[pix] = 0.0f;
        }
        else
        {
            RWTexture2D<float4> outDiffU = uavTab1_704;
            RWTexture2D<float4> outSpecU = uavTab1_672;
            outDiffU[pix] = 0.0f;
            outSpecU[pix] = 0.0f;
        }

        float clearDepth = asfloat(camBuf.Load(camBias + 56u));
        RWTexture2D<float4> outLinearDepth = uavTab1_512;
        RWTexture2D<float4> outNormalOct   = uavTab1_576;
        outLinearDepth[pix] = clearDepth.xxxx;
        outNormalOct[pix]   = 0.0f;
        return;
    }

    // 3. The pixel's place on the screen (`open_views` has opened every view already).
    const float2 uv = saturate((pixF + 0.5f) * screenParams.zw);

    // 4. Load current G-buffer, exposure, camera basis, and motion vector.
    float2 expCur = asfloat(expBuf.Load2(srv_bias(1u)));

    float3 normRGB   = gbufNormTex.Load(int3(pix, 0)).xyz;
    uint   matFlags  = gbufMatTex.Load(int3(pix, 0)).y;
    float2 mv        = mvTex.SampleLevel(s0, uv, 0.0f).xy;

    float4 cam8    = asfloat(camBuf.Load4(camBias + 8u));
    float4 cam24   = asfloat(camBuf.Load4(camBias + 24u));
    float3 cam40   = asfloat(camBuf.Load3(camBias + 40u));
    float2 mvScale = asfloat(camBuf.Load2(camBias + 76u));

    // Decode 24-bit packed 12+12 octahedral normal.
    uint3 n8 = uint3(255.0f * normRGB);
    uint n24 = n8.x | (n8.y << 8u) | (n8.z << 16u);
    float2 octRaw = mad(0.000488400517f, float2(n24 & 4095u, (n24 >> 12u) & 4095u), -1.0f);
    float3 N = decode_oct(octRaw);

    // Reconstruct linear depth and view/world-relative position.
    float2 ndc = float2(mad(uv.x, 2.0f, -1.0f), mad(uv.y, -2.0f, 1.0f));
    float linearZ = cam8.x / ((cam8.y + 1.0f) - depth);
    float3 rayDir = float3(
        mad(cam8.z,  ndc.x, mad(cam8.w,  ndc.y, cam24.x)),
        mad(cam24.y, ndc.x, mad(cam24.z, ndc.y, cam24.w)),
        mad(cam40.x, ndc.x, mad(cam40.y, ndc.y, cam40.z)));
    float3 pos = rayDir * linearZ;
#ifdef XIAOHU_NATIVE_YOUNG_LIGHT
    // What the way to a point is more by, one further to the right and one further down.
    const float3 rayRight = (2.0f * screenParams.z) * float3(cam8.z, cam24.y, cam40.x);
    const float3 rayDown = (-2.0f * screenParams.w) * float3(cam8.w, cam24.z, cam40.y);
#endif

    // This frame's light of the point, and what its gathering says of it: its own, or that of the four beside it.
    const bool leftOut = HALVES && ((pix.x + pix.y) & 1u) != 0u;
    float4 besideW = 0.0f;
    uint   roughWord;
    float3 curDiff;
    [branch]
    if (leftOut)
    {
        besideW   = beside_weights(int2(pix), int2(maxCoord), linearZ, cam8.xy);
        if (someTilesOut)
        {
            besideW = select(beside_tile_out(int2(pix)), float4(0.0f, 0.0f, 0.0f, 0.0f), besideW);
        }
        roughWord = beside_word(int2(pix), besideW);
        curDiff   = beside_light(int2(pix), besideW, expCur.x);
    }
    else
    {
        roughWord = gbufRoughTex.Load(int3(pix, 0)).x;
        curDiff   = curDiffTex.Load(int3(pix, 0)).xyz * expCur.x;
    }

    // Decode roughness and material surface class (branchless).
    uint roughBits3 = (roughWord >> 4u) & 7u;
    uint roughBits4 = roughWord & 15u;
    bool roughBit7  = ((roughWord >> 7u) & 1u) != 0u;
    float rough3 = (float)roughBits3 * 0.142857149f;
    float rough4 = (float)roughBits4 * 0.0666666701f;

    uint matId3 = matFlags & 7u;
    uint matId2 = matFlags & 3u;
    bool isMat1 = (matId2 == 1u);
    bool isMat2 = (matId3 == 2u);
    bool isMat1Or2 = isMat1 | isMat2;
    uint surfaceClass = select(isMat1, 1u,
        select(isMat2, 2u,
        select((matId3 == 3u) | ((matFlags & 64u) != 0u), 3u, 0u)));

    // Reprojected UV and gather coordinates.
    float2 prevUV = mad(mvScale, mv, uv);
    float2 prevPixF = mad(screenParams.xy, prevUV, -0.5f);
    float2 gatherUV = (floor(prevPixF) + 1.0f) * screenParams.zw;

    // 5. Temporal reprojection and diffuse GI accumulation.
    float4 reprojW = 0.0f;
    float3 diffOut = curDiff;
    float  blendFactor = 0.0f;
    float  specHistFactor = 1.0f;
    int    effHistCount = 1;
    int    lightFrames = 1; // of the diffuse light: Xiaohu Native's (`light_nearby.hlsli`)
    bool   lightFound = false;
    bool   lightNearby = false;
    float  negMaxPrevDepth = asfloat(0x80000000u);
    float  prevExp = 0.0f;
    bool4  prevProbe = false;

    bool reprojInBounds = (enableReproj != 0u) &
        (abs(mad(prevUV.x, 2.0f, -1.0f)) < 1.0f) &
        (abs(mad(prevUV.y, -2.0f, 1.0f)) < 1.0f);

    if (reprojInBounds)
    {
        float4 gPrevSigned = prevDepthTex.GatherRed(s0, gatherUV);
        float4 gPrevDepth = abs(gPrevSigned);
        prevProbe = gPrevSigned < 0.0f;
        float4 gPrevNormX = prevNormTex.GatherRed(s0, gatherUV);
        float4 gPrevNormY = prevNormTex.GatherGreen(s0, gatherUV);
        uint4  gPrevMeta  = asuint(prevMetaTex.GatherRed(s0, gatherUV));

        // Reproject current position through previous view-projection to gauge parallax speed.
        float4 r0 = asfloat(cbPrevVP_d(26));
        float4 r1 = asfloat(cbPrevVP_d(27));
        float4 r2 = asfloat(cbPrevVP_d(28));
        float4 r3 = asfloat(cbPrevVP_d(29));

        float3 clipXYW = pos.x * r0.xyw + pos.y * r1.xyw + pos.z * r2.xyw + r3.xyw;
        float2 clipNdc = clipXYW.xy / clipXYW.z;
        float du = mad(-0.5f, clipNdc.x, prevUV.x - 0.5f);
        float dv = prevUV.y - mad(clipNdc.y, -0.5f, 0.5f);
        float uvDiff = sqrt(du * du + dv * dv);
        float motionFactor = saturate(999.999939f * uvDiff);
        float normalMotionTerm = saturate(250.0f * uvDiff);

        float maxPrevDepth = max(max(gPrevDepth.w, gPrevDepth.z), max(gPrevDepth.x, gPrevDepth.y));
        negMaxPrevDepth = -maxPrevDepth;

        float2 cbMain256 = asfloat(cbMain_d(16).zw); // +256 .zw
        float  depthRejSlow = asfloat(cbMain_d(7).w); // +112 .w
        float  depthRejScale = select(motionFactor > 0.5f, cbMain256.x, depthRejSlow);
        float  depthBias = cbMain256.y;

        uint3 cbMain128 = cbMain_d(8).yzw; // +128 .yzw
        int   maxHistA = asint(cbMain128.x);
        int   maxHistB = asint(cbMain128.y);
        float normalRejParam = asfloat(cbMain128.z);

        // Vectorized 4-tap bilateral reprojection weights (Gather order: .w=(0,0), .z=(1,0), .x=(0,1), .y=(1,1)).
        int2 basePos = int2(prevPixF);
        int2 maxCoordI = int2(maxCoord);
        bool x0Ok = (basePos.x >= 0) & (basePos.x < maxCoordI.x);
        bool x1Ok = ((basePos.x + 1) >= 0) & ((basePos.x + 1) < maxCoordI.x);
        bool y0Ok = (basePos.y >= 0) & (basePos.y < maxCoordI.y);
        bool y1Ok = ((basePos.y + 1) >= 0) & ((basePos.y + 1) < maxCoordI.y);
        bool4 tapValid = and(bool4(x0Ok & y1Ok, x1Ok & y1Ok, x1Ok & y0Ok, x0Ok & y0Ok), (gPrevDepth != 0.0f));

        float invSafeZ = 1.0f / max(9.99999975e-06f, linearZ);
        float4 dz = gPrevDepth - linearZ;
        float4 relDz = min(abs(dz), abs(dz + depthBias)) * invSafeZ;
        uint4  tapClass = gPrevMeta >> 6u;
        float4 tapRough2 = (float4)((gPrevMeta >> 4u) & 3u) * 0.333333343f;
        float4 tapHist = (float4)(gPrevMeta & 15u);

        float4 disocc = select(tapClass == surfaceClass, saturate(relDz * depthRejScale), 1.0f);
        float accNormalConf = 0.0f;

        if (normalRejParam > 0.0f)
        {
            float4 ex = mad(gPrevNormX, 2.0f, -1.0f);
            float4 ey = mad(gPrevNormY, 2.0f, -1.0f);
            float4 nz = 1.0f - abs(ex) - abs(ey);
            float4 t  = saturate(-nz);
            float4 ox = ex + select(ex >= 0.0f, -t, t);
            float4 oy = ey + select(ey >= 0.0f, -t, t);
            float4 invL = rsqrt(ox * ox + oy * oy + nz * nz);
            float4 ndot = (ox * N.x + oy * N.y + nz * N.z) * invL;
            disocc = select(ndot < 0.75f, 1.0f, disocc);

            float normalMotionScale = normalRejParam * normalMotionTerm;
            float4 nConf = select(tapValid, saturate(100.0f * ((0.00999999978f - normalMotionScale) + ndot)), 0.0f);
            float maxNConf = max(max(nConf.x, nConf.y), max(nConf.z, nConf.w));
            accNormalConf = select((surfaceClass - 1u) < 2u, maxNConf, select(any(tapValid), 1.0f, 0.0f));
        }

        float2 f = frac(prevPixF);
        float2 omf = 1.0f - f;
        float4 bilinW = float4(omf.x * f.y, f.x * f.y, f.x * omf.y, omf.x * omf.y);
        reprojW = select(tapValid, bilinW * (1.0f - disocc), 0.0f);

        float wSum = reprojW.x + reprojW.y + reprojW.z + reprojW.w;
        if (!(wSum > 0.0f) && surfaceClass != LEAVES)
        {
            // This frame's light, evened out below (`light_nearby.hlsli` says why).
        }
        else if (!(wSum > 0.0f))
        {
            float4 nearby = light_nearby(prevPixF, floor(prevPixF), screenParams.zw, maxCoord, surfaceClass, N, linearZ, depthRejScale, depthBias,
                asfloat(prevExpBuf.Load(srv_bias(2u))));
            lightNearby = nearby.w > 0.0f;
            lightFound = lightNearby;
            if (lightNearby)
            {
                lightFrames = clamp((int)(nearby.w + 0.5f) + 1, 2, max(2, min(select(isMat1Or2, maxHistB, maxHistA), NEARBY_KEEPS)));
                diffOut = light_released(lerp(light_pressed(curDiff), nearby.xyz, 1.0f - 1.0f / (float)lightFrames));
            }
        }
        else
        {
            lightFound = true;
            float invWSum = 1.0f / wSum;
            reprojW *= invWSum;

            float histSum = dot(reprojW, tapHist);
            int histCount = (int)mad(histSum, 1.0f, 0.5f) + 1;

            float4 depthPenalty = mad(-0.5f * saturate(64.0f * relDz), motionFactor, 1.0f);
            float reprojConf = dot(reprojW, depthPenalty) * accNormalConf;

            // Load previous exposure, previous diffuse history, and half-res bilateral AO.
            prevExp = asfloat(prevExpBuf.Load(srv_bias(2u)));

            float4 gDiffR = prevDiffTex.GatherRed(s1, gatherUV);
            float4 gDiffG = prevDiffTex.GatherGreen(s1, gatherUV);
            float4 gDiffB = prevDiffTex.GatherBlue(s1, gatherUV);
            float3 prevDiff = weighted_gather_rgb(reprojW, gDiffR, gDiffG, gDiffB) * prevExp;

            float3 cbMain512 = asfloat(cbMain_d(32).xyz);
            float  useRoughDisocc = asfloat(cbMain_d(13).w); // +208 .w
            float  specHistScale  = asfloat(cbMain_d(30).z); // +480 .z

            float conf = reprojConf;
            if (((matFlags & 23u) != 3u) & (useRoughDisocc > 0.0f) & !roughBit7 & (matId3 != 5u))
            {
                float4 gHalfZ = halfDepthAoTex.GatherGreen(s1, uv);
                float2 halfF = frac(mad(cbMain512.xy, uv, -0.5f));
                float2 halfOmf = 1.0f - halfF;
                float invSafeZ2 = 1.0f / max(0.00100000005f, linearZ);

                float4 halfPass = select(abs(gHalfZ - linearZ) * invSafeZ2 < 0.0500000007f, 1.0f, 0.0f);
                float4 hw = halfPass * float4(
                    halfF.y * halfOmf.x,
                    halfF.x * halfF.y,
                    halfF.x * halfOmf.y,
                    halfOmf.x * halfOmf.y);

                float halfAo = 1.0f;
                if (any(hw > 0.0f))
                {
                    float4 gHalfAo = halfDepthAoTex.GatherRed(s1, uv);
                    halfAo = dot(gHalfAo, hw) / (hw.x + hw.y + hw.z + hw.w);
                }

                float ao1 = saturate(halfAo);
                float ao2 = ao1 * ao1;
                float ao4 = ao2 * ao2;
                float prevRough2 = dot(reprojW, tapRough2);
                float2 cbMain176 = asfloat(cbMain_d(11).zw); // +176 .zw
                float invDenom = 1.0f / (cbMain176.x - cbMain176.y);
                invDenom = select(isinf(invDenom), abs(invDenom), invDenom);
                float roughRamp = saturate((abs(rough3 - prevRough2) - cbMain176.y) * invDenom);
                float roughMod = mad(cbMain512.z, rough3 - 1.0f, 1.0f);
                conf = (reprojConf * ao4) * roughRamp * roughMod;
            }

            float2 cbMain400 = asfloat(cbMain_d(25).xy);
            float roughMod4 = select(isMat1Or2 & (cbMain400.x > 0.0f), mad(cbMain400.y, 1.0f - rough4, rough4), rough4);

            specHistFactor = specHistScale * roughMod4;
            effHistCount = min((int)max(1.0f, 16.0f * conf * specHistFactor), histCount);
            int maxHist = select(isMat1Or2, maxHistB, maxHistA);
            int clampedHist = min(maxHist, effHistCount);
            blendFactor = 1.0f - (1.0f / (float)clampedHist);
            // Leaves keep their diffuse light for longer than the title says; all else is mixed as before.
            lightFrames = surfaceClass == LEAVES ? max(effHistCount, min(LEAVES_KEEP, histCount)) : effHistCount;
            float lightFactor = 1.0f - (1.0f / (float)min(maxHist, lightFrames));

            // Perceptually compressed HDR temporal blend for diffuse GI.
            float3 prevComp = select(prevDiff > 1.0f, sqrt(prevDiff), prevDiff);
            float3 curComp  = select(curDiff  > 1.0f, sqrt(curDiff),  curDiff);
#ifdef XIAOHU_NATIVE_YOUNG_LIGHT
            [branch]
            if (surfaceClass != LEAVES && lightFrames <= YOUNG)
            {
                curComp = light_young(int2(pix), leftOut ? int2(1, 0) : int2(0, 0), int2(maxCoord), someTilesOut, surfaceClass, N, pos, linearZ, rayDir, rayRight,
                    rayDown, cam8.xy, curComp, expCur.x, lightFrames, true);
            }
#endif
            float3 blended  = lerp(curComp, prevComp, lightFactor);
            diffOut = select(blended > 1.0f, blended * blended, blended);
        }
    }
    if ((enableReproj != 0u) & !lightFound)
    {
#ifdef XIAOHU_NATIVE_YOUNG_LIGHT
        // (What came into the picture at its edge takes the nine: in a turn that is a great deal, and nobody looks there.)
        [branch]
        if (surfaceClass != LEAVES)
        {
            diffOut = light_released(light_young(int2(pix), leftOut ? int2(1, 0) : int2(0, 0), int2(maxCoord), someTilesOut, surfaceClass, N, pos, linearZ, rayDir,
                rayRight, rayDown, cam8.xy, light_pressed(curDiff), expCur.x, 1, reprojInBounds));
        }
        else
#endif
        diffOut = light_released(light_round(int2(pix), leftOut ? int2(1, 0) : int2(0, 0), int2(maxCoord), surfaceClass, linearZ, cam8.xy, light_pressed(curDiff), expCur.x));
    }

    // 6. Store diffuse GI, signed linear depth, octahedral normal, and packed history metadata.
    float3 diffFinal = diffOut * expCur.y;
    uint giFlags = giFlagsTex.Load(int3(pix, 0)).y;
    bool hasSpec  = ((giFlags >> 2u) & 1u) != 0u;
    bool hasTrans = (giFlags & 8u) != 0u;

    if (packFlag != 0u)
    {
        RWTexture2D<float4> outDiffP = uavTab1_736;
        outDiffP[pix] = asfloat(pack_rgb9e5(diffFinal)).xxxx;
    }
    else
    {
        RWTexture2D<float4> outDiffU = uavTab1_704;
        outDiffU[pix] = float4(diffFinal, 0.0f);
    }

    RWTexture2D<float4> outLinearDepth = uavTab1_512;
    RWTexture2D<float4> outMeta        = uavTab1_544;
    RWTexture2D<float4> outNormalOct   = uavTab1_576;

    outLinearDepth[pix] = select(hasSpec, -linearZ, linearZ).xxxx;
    outNormalOct[pix]   = float4(encode_oct_unorm(N), 0.0f, 0.0f);

    uint rough2Packed = (uint)(0.428571463f * (float)roughBits3);
    if (lightNearby & (hasSpec | hasTrans))
    {
        lightFrames = min(lightFrames, NEARBY_KEEPS_MIRRORED);
    }
    uint metaWord = (surfaceClass << 6u) | (rough2Packed << 4u) | (uint)min(15, lightFrames);
    outMeta[pix] = asfloat(metaWord).xxxx;

    // Lazily compute shared tonemap parameters and view-ray alignment only when needed.
    uint packSpecFlag = cbTonemap_d(42).x;

    float tonemapScale = 0.0f;
    float viewAlign = 0.0f;
    if (hasSpec | (hasTrans & (blendFactor > 0.0f)))
    {
        tonemapScale = asfloat(cbTonemap_d(9).x) * expLutTex.Load(int3(0, 0, 0)).x;

        if (blendFactor > 0.0f)
        {
            float3 pr0 = asfloat(cbMain_d(21).xyz);
            float3 pr1 = asfloat(cbMain_d(22).xyz);
            float3 pr2 = asfloat(cbMain_d(23).xyz);
            float2 prevNdc = float2(mad(prevUV.x, 2.0f, -1.0f), mad(prevUV.y, -2.0f, 1.0f));
            float3 prevRay = float3(
                mad(pr0.x, prevNdc.x, mad(pr0.y, prevNdc.y, pr0.z)),
                mad(pr1.x, prevNdc.x, mad(pr1.y, prevNdc.y, pr1.z)),
                mad(pr2.x, prevNdc.x, mad(pr2.y, prevNdc.y, pr2.z)));
            float3 prevDir = normalize(prevRay * negMaxPrevDepth);
            float3 curDir  = normalize(pos);
            viewAlign = saturate((-dot(curDir, prevDir) - 0.995000005f) * 200.000198f);
        }
    }

    // 7. Specular GI temporal accumulation.
    if (hasSpec)
    {
        float3 curSpec = leftOut ? beside_mirrored(curSpecTex, 4u, int2(pix), besideW, expCur.x, curDiff) : curSpecTex.Load(int3(pix, 0)).xyz * expCur.x;
        float3 tmSpec  = tonemap_fwd(curSpec, tonemapScale);

        if (blendFactor > 0.0f)
        {
            float4 gSpecR = prevSpecTex.GatherRed(s1, gatherUV);
            float4 gSpecG = prevSpecTex.GatherGreen(s1, gatherUV);
            float4 gSpecB = prevSpecTex.GatherBlue(s1, gatherUV);
            // The previous depth's sign says whose colour the history holds: below 0 the probes', else
            // a ray's. Only the probes' may be blended here, or a ray's colour stays as a stain. Taps
            // that are all the probes' keep their weights; with none left the current sample is taken.
            float4 specW = select(prevProbe, reprojW, 0.0f);
            float  specSum = specW.x + specW.y + specW.z + specW.w;
            bool   anyProbe = specSum > 0.0f;
            specW = select(all(prevProbe), specW, specW / select(anyProbe, specSum, 1.0f));
            float3 prevSpec = weighted_gather_rgb(specW, gSpecR, gSpecG, gSpecB) * prevExp;
            float3 tmPrevSpec = tonemap_fwd(prevSpec, tonemapScale);
            tmSpec = lerp(tmSpec, tmPrevSpec, select(anyProbe, (blendFactor * specHistFactor) * viewAlign, 0.0f));
        }

        float3 specFinal = tonemap_inv(tmSpec, tonemapScale) * expCur.y;

        if (packSpecFlag != 0u)
        {
            RWTexture2D<float4> outSpec2P = uavTab1_608;
            outSpec2P[pix] = asfloat(pack_rgb9e5(specFinal)).xxxx;
        }
        else
        {
            RWTexture2D<float4> outSpec2U = uavTab1_800;
            outSpec2U[pix] = float4(specFinal, 0.0f);
        }

        RWTexture2D<float4> outSpecAlways = uavTab1_768;
        outSpecAlways[pix] = float4(specFinal, 0.0f);
    }

    // 8. Secondary specular / translucent GI temporal accumulation.
    float3 transFinal = 0.0f;
    if (hasTrans)
    {
        float3 transVal = leftOut ? beside_mirrored(curTransTex, 8u, int2(pix), besideW, expCur.x, curDiff) : curTransTex.Load(int3(pix, 0)).xyz * expCur.x;

        if (blendFactor > 0.0f)
        {
            float4 gTR = prevTransTex.GatherRed(s1, gatherUV);
            float4 gTG = prevTransTex.GatherGreen(s1, gatherUV);
            float4 gTB = prevTransTex.GatherBlue(s1, gatherUV);
            float4 tw = select((gTR + gTG + gTB) > 0.0f, reprojW, 0.0f);
            float twSum = tw.x + tw.y + tw.z + tw.w;
            if (twSum > 0.0f)
            {
                float3 prevTransRaw = weighted_gather_rgb(tw, gTR, gTG, gTB) / twSum;
                if (any(prevTransRaw > 0.0f))
                {
                    float3 tmTrans     = tonemap_fwd(transVal, tonemapScale);
                    float3 tmPrevTrans = tonemap_fwd(prevTransRaw * prevExp, tonemapScale);
                    tmTrans = lerp(tmTrans, tmPrevTrans, (blendFactor * specHistFactor) * viewAlign);
                    transVal = tonemap_inv(tmTrans, tonemapScale);
                }
            }
        }

        transFinal = transVal * expCur.y;
    }

    if (packSpecFlag != 0u)
    {
        RWTexture2D<float4> outSpecP = uavTab1_640;
        outSpecP[pix] = select(hasTrans, asfloat(pack_rgb9e5(transFinal)).xxxx, 0.0f);
    }
    else
    {
        RWTexture2D<float4> outSpecU = uavTab1_672;
        outSpecU[pix] = float4(transFinal, 0.0f);
    }

    // 9. Half-resolution 6-5-5 temporal accumulation (even pixels only).
    if (((pix.x | pix.y) & 1u) == 0u)
    {
        uint2 halfPix = pix >> 1u;
        uint cur16 = curHalfTex.Load(int3(halfPix, 0)).x;
        float3 c = float3(
            saturate((float)(cur16 & 63u) * 0.0158730168f),
            saturate((float)((cur16 >> 6u) & 31u) * 0.0322580636f),
            saturate((float)((cur16 >> 11u) & 31u) * 0.0322580636f));

        if ((saturate(prevUV.x) == prevUV.x) & (saturate(prevUV.y) == prevUV.y))
        {
            uint2 prevHalfPix = uint2(round(prevPixF * 0.5f));
            uint prev16 = prevHalfTex.Load(int3(prevHalfPix, 0)).x;
            float3 p = float3(
                saturate((float)(prev16 & 63u) * 0.0158730168f),
                saturate((float)((prev16 >> 6u) & 31u) * 0.0322580636f),
                saturate((float)((prev16 >> 11u) & 31u) * 0.0322580636f));
            c = lerp(c, p, blendFactor);
        }

        uint p0 = (uint)(63.0f * saturate(c.x));
        uint p1 = (uint)(31.0f * saturate(c.y));
        uint p2 = (uint)(31.0f * saturate(c.z));
        uint packed16 = p0 | (p1 << 6u) | (p2 << 11u);

        RWTexture2D<float4> outHalfTex = uavTab1_832;
        outHalfTex[halfPix] = asfloat(packed16).xxxx;
    }
}
