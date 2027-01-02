// 34fb51b8a0312e82, compute: shine-only rested form without ray tracing (`XIAOHU_NATIVE_PC_PROBES_SHINE`, `render/probes_shine.rs`).
// Same bindings (`MIXING_WANTS`) and same non-diffuse outputs as `34fb51b8a0312e82.rested.lean.compute.hlsl`.
//
// Used only when ray tracing is off, `SKY_LIGHT` and `REFLECT_SKY` are off, and `render/estimate.rs` (`Role::Resolves`) immediately overwrites
// `lightOut` (`u1.22`/`u1.23`) unread on every non-sky pixel (`depth > 0`). Sky and masked-tile clears still write `lightOut = 0` so
// `ESTIMATE_RAISE_FAST` remains exact.
//
// Eliminated work vs `34fb51b8a0312e82.rested.lean.compute.hlsl`:
// 1. Never reads `pastLightTex` (`t1`) and never writes `lightOut` on non-sky pixels.
// 2. Matte-warp fast path (`WaveActiveAllTrue(!wantCoat && !wantGloss)`): skips `pastDepthTex`, `pastNormalTex`, `PrevVP`, `exposureBuf`,
//    `pastExposureBuf`, `pastCoatTex`, `pastGlossTex`, and the 5-ring 40-tap search; writes exact `depthOut`, `normalOut`, `glossOut = 0`,
//    reprojected `noteOut`, and even-pixel `distOut`.
// 3. Inside mixed warps, matte lanes skip the 5-ring search while shiny lanes run the exact `rested.lean` reprojection and fallback for coat/gloss.
//
// Made with: dxc -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug 34fb51b8a0312e82.rested.shine.compute.hlsl -Fo 34fb51b8a0312e82.rested.shine.dxil

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };
cbuffer Main : register(b128, space1) { uint4 cbMain[33]; };
cbuffer Tonemap : register(b129, space1) { uint4 cbTonemap[43]; };
cbuffer Tile : register(b130, space1) { uint4 cbTile[158]; };
cbuffer PrevVP : register(b131, space1) { uint4 cbPrevVP[30]; };

ByteAddressBuffer viewBuf : register(t128, space1);
ByteAddressBuffer pastExposureBuf : register(t129, space1);
ByteAddressBuffer exposureBuf : register(t130, space1);
ByteAddressBuffer tables : register(t252, space1);

Texture2D<float4> pastCoatTex : register(t0, space2);
Texture2D<float4> pastGlossTex : register(t2, space2);
Texture2D<float4> pastNormalTex : register(t5, space2);
Texture2D<uint4> holeTex : register(t6, space2);
Texture2D<uint4> kindTex : register(t7, space2);
Texture2D<float4> motionTex : register(t8, space2);
Texture2D<float4> depthTex : register(t9, space2);
Texture2D<float4> pastDepthTex : register(t10, space2);
Texture2D<float4> normalTex : register(t11, space2);
Texture2D<float4> pastNoteTex : register(t13, space2);
Texture2D<uint4> markTex : register(t15, space2);
Texture2D<uint4> pastDistanceTex : register(t16, space2);

RWTexture2D<float4> glossPackedOut : register(u0, space2);
RWTexture2D<float4> glossOut : register(u1, space2);
RWTexture2D<float4> depthOut : register(u2, space2);
RWTexture2D<float4> normalOut : register(u3, space2);
RWTexture2D<float4> noteOut : register(u4, space2);
RWTexture2D<float4> coatPackedOut : register(u5, space2);
RWTexture2D<float4> coatKeptOut : register(u6, space2);
RWTexture2D<float4> coatOut : register(u7, space2);

SamplerState nearSamp : register(s0, space0);
SamplerState softSamp : register(s1, space0);

uint Slot(uint entry)
{
    return WaveReadLaneFirst(tables.Load(((ud[1].y + entry) >> 5u) << 2u) & 0x0fffffffu);
}
#define LIGHT 704u
#define LIGHT_PACKED 736u
#define DISTANCE 832u

#define NOTHING float4(0.0, 0.0, 0.0, 0.0)

uint Nudge(uint i) { return ((ud[1].z >> (i << 1)) & 3) << 2; }

#define VIEW(o) (Nudge(0) + (o))
#define PAST_EXPOSURE(o) (Nudge(1) + (o))
#define EXPOSURE(o) (Nudge(2) + (o))

float4 Gather(uint row) { return asfloat(cbMain[row]); }
float4 Past(uint row) { return asfloat(cbPrevVP[row]); }

struct Eye
{
    float4 a;
    float4 b;
    float3 c;
};

struct Four
{
    float4 r;
    float4 g;
    float4 b;
};

float3 Ray(Eye e, float x, float y)
{
    return float3(mad(e.a.z, x, mad(e.a.w, y, e.b.x)), mad(e.b.y, x, mad(e.b.z, y, e.b.w)), mad(e.c.x, x, mad(y, e.c.y, e.c.z)));
}

Four Around(Texture2D<float4> from, float2 corner)
{
    Four f;
    f.r = from.GatherRed(softSamp, corner);
    f.g = from.GatherGreen(softSamp, corner);
    f.b = from.GatherBlue(softSamp, corner);
    return f;
}

float Mix(float4 c, float4 w) { return mad(c.x, w.x, mad(c.y, w.y, mad(c.w, w.w, c.z * w.z))); }

float3 Blend(Four f, float4 w) { return float3(Mix(f.r, w), Mix(f.g, w), Mix(f.b, w)); }

float4 Packed(float3 c)
{
    c = min(max(c, 0.0), 65408.0);
    float e = asfloat(2139095040 & (125845504 + asuint(max(max(max(1.52587891e-05, c.x), c.y), c.z))));
    return asfloat((asuint(e + c.z) << 18 | ((asuint(e) << 4) + 268435456)) | asuint(e + c.y) << 9 | (511 & asuint(e + c.x))).xxxx;
}

#define ALIKE_SQ 0.5625
#define APART 0.15
#define RINGS 5
#define BESIDE 8

static const int2 Beside[BESIDE] = { int2(2, 0), int2(-2, 0), int2(0, 2), int2(0, -2), int2(2, 2), int2(-2, -2), int2(2, -2), int2(-2, 2) };

bool AlikeNote(int2 at, float spotZ, uint spotKind, float3 spotN, float alikeThresh, int2 size, out uint foundNote)
{
    foundNote = 0;
    if (any(at < 0) || any(at >= size))
        return false;
    float gap = abs(pastDepthTex.Load(int3(at, 0)).x) - spotZ;
    if (gap == -spotZ || APART * spotZ < min(abs(gap), abs(Gather(16).w + gap)))
        return false;
    uint n = asuint(pastNoteTex.Load(int3(at, 0)).x);
    if (n >> 6 != spotKind)
        return false;
    float2 wasN2 = pastNormalTex.Load(int3(at, 0)).xy;
    float nx = mad(wasN2.x, 2.0, -1.0);
    float ny = mad(wasN2.y, 2.0, -1.0);
    float nz = (1.0 - abs(nx)) - abs(ny);
    float nt = saturate(-nz);
    nx += nx >= 0.0 ? -nt : nt;
    ny += ny >= 0.0 ? -nt : nt;
    float d = mad(nx, spotN.x, mad(ny, spotN.y, nz * spotN.z));
    float len2 = mad(nx, nx, mad(ny, ny, nz * nz));
    if (!(d > 0.0 && d * d > alikeThresh * len2))
        return false;
    foundNote = n;
    return true;
}

float3 Gleam(int2 at, inout float seen)
{
    float3 gleam = pastGlossTex.Load(int3(at, 0)).xyz;
    seen += any(0.0 < gleam) ? 1.0 : 0.0;
    return gleam;
}

[numthreads(8, 4, 1)]
void main(uint3 group : SV_GroupID, uint3 local : SV_GroupThreadID)
{
    uint2 pixel = uint2((group.x << 3) + local.x, (group.y << 2) + local.y);
    float4 screen = Gather(1);
    float2 at = float2(pixel);
    if (screen.y + -1.0 < at.y || screen.x + -1.0 < at.x)
        return;

    float depth = depthTex.Load(int3(pixel, 0)).x;
    bool holeEnabled = cbTile[157].w != 0 && cbTile[157].z != 0;
    uint hole = 0;
    if (holeEnabled) {
        if (WaveIsFirstLane())
            hole = holeTex.Load(int3(group.x >> 1, group.y >> 2, 0)).x;
        hole = WaveReadLaneFirst(hole);
    }
    if (depth == 0.0 || (holeEnabled && hole != 0)) {
        RWTexture2D<float4> lightOut = ResourceDescriptorHeap[Slot(cbMain[2].w == 0 ? LIGHT : LIGHT_PACKED)];
        lightOut[pixel] = NOTHING;
        if (cbMain[2].w == 0)
            glossOut[pixel] = NOTHING;
        else
            glossPackedOut[pixel] = NOTHING;
        depthOut[pixel] = asfloat(WaveReadLaneFirst(viewBuf.Load(VIEW(56)))).xxxx;
        normalOut[pixel] = NOTHING;
        return;
    }

    uint marks = markTex.Load(int3(pixel, 0)).y;
    bool wantCoat = (marks & 4) != 0;
    bool wantGloss = (marks & 8) != 0;
    bool wantShine = wantCoat || wantGloss;

    uint kinds = kindTex.Load(int3(pixel, 0)).y;
    bool held = (kinds & 3) == 1;
    bool lent = held || (kinds & 7) == 2;
    uint spotKind = held ? 1 : lent ? 2 : ((kinds >> 6) & 1) != 0 || (kinds & 7) == 3 ? 3 : 0;

    float4 rawNormal = normalTex.Load(int3(pixel, 0));
    uint nbits = (uint(255.0 * rawNormal.y) << 8 | uint(255.0 * rawNormal.x)) | (uint(255.0 * rawNormal.z) << 16);
    float2 octUV = mad(0.000488400517, float2(nbits & 4095u, (nbits >> 12) & 4095u), -1.0);

    float2 uv = saturate(screen.zw * (0.5 + at));
    uint2 grid;
    motionTex.GetDimensions(grid.x, grid.y);
    float2 motionOffset = WaveReadLaneFirst(0.001953125 / float2(max(grid, 1)));
    float2 motion = motionTex.SampleLevel(nearSamp, uv + motionOffset, 0.0).xy;

    Eye eye;
    eye.a = asfloat(WaveReadLaneFirst(viewBuf.Load4(VIEW(8))));
    float2 motionScale = asfloat(WaveReadLaneFirst(viewBuf.Load2(VIEW(76))));
    float spotZ = eye.a.x * (1.0 / ((eye.a.y + 1.0) - depth));
    float2 from = mad(motionScale, motion, uv);
    float2 cell = mad(screen.xy, from, -0.5);

    if (WaveActiveAllTrue(!wantShine)) {
        if (cbTonemap[42].x == 0)
            glossOut[pixel] = NOTHING;
        else
            glossPackedOut[pixel] = NOTHING;
        depthOut[pixel] = spotZ.xxxx;
        normalOut[pixel] = float4(saturate(mad(octUV, 0.5, 0.5)), 0.0, 0.0);
        int2 near = int2(0.5 + clamp(cell, 0.0, screen.xy + -1.0));
        uint wasNote = asuint(pastNoteTex.Load(int3(near, 0)).x);
        bool keepHist = all(0.0 < from) && all(from < 1.0) && (wasNote >> 6) == spotKind;
        if (keepHist) {
            float wasZ = abs(pastDepthTex.Load(int3(near, 0)).x);
            float gap = wasZ - spotZ;
            keepHist = wasZ != 0.0 && min(abs(gap), abs(Gather(16).w + gap)) <= APART * spotZ;
        }
        uint keepNote = keepHist ? (wasNote & 63) : (wasNote & 48);
        noteOut[pixel] = asfloat((spotKind << 6) | keepNote).xxxx;
        if (((pixel.x | pixel.y) & 1) == 0) {
            RWTexture2D<float4> distOut = ResourceDescriptorHeap[Slot(DISTANCE)];
            int2 far = int2(round(0.5 * clamp(cell, 0.0, screen.xy + -1.0)));
            distOut[(pixel + 1) >> 1] = asfloat(pastDistanceTex.Load(int3(far, 0)).x).xxxx;
        }
        return;
    }

    eye.b = asfloat(WaveReadLaneFirst(viewBuf.Load4(VIEW(24))));
    eye.c = asfloat(WaveReadLaneFirst(viewBuf.Load3(VIEW(40))));

    float oz = (1.0 - abs(octUV.x)) - abs(octUV.y);
    float ot = saturate(-oz);
    float3 spotN = float3(octUV.x + (octUV.x >= 0.0 ? -ot : ot), octUV.y + (octUV.y >= 0.0 ? -ot : ot), oz);
    float spotLen2 = dot(spotN, spotN);
    float alikeThresh = ALIKE_SQ * spotLen2;
    int2 last = int2(screen.xy + -1.0);

    float3 coat = 0.0;
    float3 gloss = 0.0;
    float whole = 0.0;
    float count = 0.0;
    uint note = 0;

    bool staticLane = all(motion == 0.0) && all(int2(pixel) < last);
    if (WaveActiveAllTrue(staticLane)) {
        float was = abs(pastDepthTex.Load(int3(pixel, 0)).x);
        uint wasNote = asuint(pastNoteTex.Load(int3(pixel, 0)).x);
        bool found = was != 0.0;
        bool good = found && (wasNote >> 6) == spotKind;
        if (WaveActiveAnyTrue(lent || good)) {
            float alike = 1.0;
            float3 pos = spotZ * Ray(eye, mad(uv.x, 2.0, -1.0), mad(uv.y, -2.0, 1.0));
            float3 clip = Past(29).xyw + mad(Past(28).xyw, pos.z, mad(Past(27).xyw, pos.y, Past(26).xyw * pos.x));
            float2 slip = mad(float2(-0.5, 0.5), clip.xy * (1.0 / clip.z), -0.5 + from);
            float moved = length(slip);
            float swift = saturate(999.999939 * moved);
            float4 edge = Gather(16);
            if (0.0 < Gather(8).w) {
                float2 wasN2 = pastNormalTex.Load(int3(pixel, 0)).xy;
                float nx = mad(wasN2.x, 2.0, -1.0);
                float ny = mad(wasN2.y, 2.0, -1.0);
                float nz = (1.0 - abs(nx)) - abs(ny);
                float nt = saturate(-nz);
                nx += nx >= 0.0 ? -nt : nt;
                ny += ny >= 0.0 ? -nt : nt;
                float d = mad(nx, spotN.x, mad(ny, spotN.y, nz * spotN.z));
                float len2 = mad(nx, nx, mad(ny, ny, nz * nz));
                good = good && (d >= 0.0 && d * d >= alikeThresh * len2);
                if (lent) {
                    float slack = Gather(8).w * saturate(250.0 * moved);
                    float facing = d * rsqrt(spotLen2 * len2);
                    alike = found ? saturate(100.0 * ((0.00999999978 - slack) + facing)) : 0.0;
                }
            }
            float gap = was - spotZ;
            float off = min(abs(gap), abs(edge.w + gap)) * (1.0 / max(9.99999975e-06, spotZ));
            float keep = good ? 1.0 - saturate(off * (0.5 < swift ? edge.z : Gather(7).w)) : 0.0;
            if (0.0 < keep) {
                whole = keep;
                float fade = mad(saturate(64.0 * off), -0.5 * swift, 1.0) * alike;
                count = min(float(wasNote & 15), max(1.0, Gather(30).z * (16.0 * fade)));
                note = wasNote;
                if (wantCoat)
                    coat = pastCoatTex.Load(int3(pixel, 0)).xyz;
                if (wantGloss) {
                    float3 g = pastGlossTex.Load(int3(pixel, 0)).xyz;
                    gloss = 0.0 < (g.g + g.r) + g.b ? g : 0.0;
                }
            }
        }
    } else {
        float2 corner = screen.zw * (1.0 + floor(cell));
        float4 share = 0.0;
        bool allGood = false;
        if (all(0.0 < from) && all(from < 1.0)) {
            float4 was = abs(pastDepthTex.GatherRed(nearSamp, corner));
            uint4 notes = asuint(pastNoteTex.GatherRed(nearSamp, corner));
            float2 f = min(frac(cell), 0.99999994);
            float2 g = 1.0 - f;
            int2 first = int2(cell);
            bool2 here = first < last;
            bool2 next = first + 1 < last;
            bool4 found = and(was != 0.0, bool4(here.x && next.y, next.x && next.y, next.x && here.y, here.x && here.y));
            bool4 good = and(found, (notes >> 6) == spotKind);
            float3 pos = spotZ * Ray(eye, mad(uv.x, 2.0, -1.0), mad(uv.y, -2.0, 1.0));
            float3 clip = Past(29).xyw + mad(Past(28).xyw, pos.z, mad(Past(27).xyw, pos.y, Past(26).xyw * pos.x));
            float2 slip = mad(float2(-0.5, 0.5), clip.xy * (1.0 / clip.z), -0.5 + from);
            float moved = length(slip);
            float swift = saturate(999.999939 * moved);
            float4 edge = Gather(16);
            float alike = 1.0;
            if (0.0 < Gather(8).w && WaveActiveAnyTrue(lent || any(good))) {
                float4 wasX = pastNormalTex.GatherRed(nearSamp, corner);
                float4 wasY = pastNormalTex.GatherGreen(nearSamp, corner);
                float4 nx = mad(wasX, 2.0, -1.0);
                float4 ny = mad(wasY, 2.0, -1.0);
                float4 nz = (1.0 - abs(nx)) - abs(ny);
                float4 nt = saturate(-nz);
                nx += select(nx >= 0.0, -nt, nt);
                ny += select(ny >= 0.0, -nt, nt);
                float4 d = mad(nx, spotN.x, mad(ny, spotN.y, nz * spotN.z));
                float4 len2 = mad(nx, nx, mad(ny, ny, nz * nz));
                good = and(good, and(d >= 0.0, d * d >= alikeThresh * len2));
                if (lent) {
                    float slack = Gather(8).w * saturate(250.0 * moved);
                    float4 facing = d * rsqrt(spotLen2 * len2);
                    float4 near4 = select(found, saturate(100.0 * ((0.00999999978 - slack) + facing)), 0.0);
                    alike = max(max(near4.x, near4.y), max(near4.z, near4.w));
                }
            }
            float4 gap = was - spotZ;
            float4 off = min(abs(gap), abs(edge.w + gap)) * (1.0 / max(9.99999975e-06, spotZ));
            float4 keep = select(good, 1.0 - saturate(off * (0.5 < swift ? edge.z : Gather(7).w)), 0.0);
            float4 part = float4(g.x * f.y, f.y * f.x, g.y * f.x, g.y * g.x) * keep;
            whole = (part.x + part.y) + (part.z + part.w);
            if (0.0 < whole) {
                share = part * (1.0 / whole);
                float fade = dot(share, mad(saturate(64.0 * off), -0.5 * swift, 1.0)) * alike;
                count = float(int(0.5 + dot(share, float4(notes & 15))));
                count = min(count, max(1.0, Gather(30).z * (16.0 * fade)));
                float most = max(max(share.x, share.y), max(share.z, share.w));
                note = share.x == most ? notes.x : share.y == most ? notes.y : share.z == most ? notes.z : notes.w;
                allGood = all(good) && all(0.0 < keep);
            }
        }
        if (0.0 < whole) {
            float uEff = share.y + share.z;
            float vEff = share.x + share.y;
            float delta = share.y - uEff * vEff;
            bool canSample = allGood && all(cell >= 0.0) && abs(delta) <= 0.004;
            if (WaveActiveAllTrue(canSample)) {
                float2 sampleUV = (floor(cell) + 0.5 + saturate(float2(uEff, vEff))) * screen.zw;
                if (wantCoat)
                    coat = pastCoatTex.SampleLevel(softSamp, sampleUV, 0.0).xyz;
            } else {
                if (wantCoat)
                    coat = Blend(Around(pastCoatTex, corner), share);
            }
            if (wantGloss) {
                Four glosses = Around(pastGlossTex, corner);
                float4 w = select(0.0 < (glosses.g + glosses.r) + glosses.b, share, 0.0);
                float gleams = (w.w + w.z) + (w.x + w.y);
                gloss = 0.0 < gleams ? (1.0 / gleams) * Blend(glosses, w) : 0.0;
            }
        }
    }

    if (!(0.0 < whole)) {
        int2 size = int2(screen.xy);
        int2 near = int2(0.5 + clamp(cell, 0.0, screen.xy + -1.0));
        if (wantShine) {
            float beside = 0.0;
            float gleams = 0.0;
            [loop] for (uint ring = 0; ring < RINGS && beside == 0.0; ring++) {
                [loop] for (uint k = 0; k < BESIDE; k++) {
                    int2 there = near + (Beside[k] << ring);
                    uint foundNote;
                    if (AlikeNote(there, spotZ, spotKind, spotN, alikeThresh, size, foundNote)) {
                        beside += 1.0;
                        if (wantCoat)
                            coat += pastCoatTex.Load(int3(there, 0)).xyz;
                        if (wantGloss)
                            gloss += Gleam(there, gleams);
                        note = foundNote;
                    }
                }
            }
            if (beside == 0.0) {
                beside = 1.0;
                if (wantCoat)
                    coat = pastCoatTex.Load(int3(near, 0)).xyz;
                if (wantGloss)
                    gloss = Gleam(near, gleams);
                note = asuint(pastNoteTex.Load(int3(near, 0)).x);
            }
            float invBeside = 1.0 / beside;
            if (wantCoat)
                coat *= invBeside;
            if (wantGloss)
                gloss *= 1.0 / max(1.0, gleams);
        } else {
            note = asuint(pastNoteTex.Load(int3(near, 0)).x);
        }
    }

    float again = asfloat(WaveReadLaneFirst(exposureBuf.Load(EXPOSURE(4))))
                * asfloat(WaveReadLaneFirst(pastExposureBuf.Load(PAST_EXPOSURE(0))));
    if (wantCoat) {
        if (cbTonemap[42].x == 0)
            coatOut[pixel] = float4(again * coat, 0.0);
        else
            coatPackedOut[pixel] = Packed(again * coat);
        coatKeptOut[pixel] = float4(again * coat, 0.0);
    }
    if (cbTonemap[42].x == 0)
        glossOut[pixel] = wantGloss ? float4(again * gloss, 0.0) : NOTHING;
    else
        glossPackedOut[pixel] = wantGloss ? Packed(again * gloss) : NOTHING;

    depthOut[pixel] = (wantCoat ? -spotZ : spotZ).xxxx;
    normalOut[pixel] = float4(saturate(mad(octUV, 0.5, 0.5)), 0.0, 0.0);
    noteOut[pixel] = asfloat((spotKind << 6 | (note & 48)) | uint(count)).xxxx;
    if (((pixel.x | pixel.y) & 1) == 0) {
        RWTexture2D<float4> distOut = ResourceDescriptorHeap[Slot(DISTANCE)];
        int2 far = int2(round(0.5 * clamp(cell, 0.0, screen.xy + -1.0)));
        distOut[(pixel + 1) >> 1] = asfloat(pastDistanceTex.Load(int3(far, 0)).x).xxxx;
    }
}
