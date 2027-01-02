// mvfg.hlsl - our own frame generation from the title's motion vectors and depth (src/render/mvfg.rs). From Classic's
// mvfg.hlsl, pass for pass; its rules and their numbers were tuned against real frames. One source, compiled once per
// pass with PASS defined, by native/tools/frame-shaders/build.ps1:
//
//   dxc -T cs_6_0 -E main -D PASS=<0 to 6, 8, 9> -Fo mvfg_<pass>.dxil mvfg.hlsl
//   dxc -T cs_6_0 -E main -D PASS=<0, 2, 3, 6, 9> -D MVFG_FINE=1 -Fo mvfg_<pass>_fine.dxil mvfg.hlsl
//   dxc -T cs_6_0 -E main -D PASS=<6, 9> -D MVFG_FINE=1 -D MVFG_LIGHT=1 -Fo mvfg_<pass>_light.dxil mvfg.hlsl
//
// Convention: motion vectors in render pixels after the title's scale, pointing from frame B (the newer, t = 1) to
// frame A (the older, t = 0): A(p + m(p)) = B(p). Depth is kept as rz, 1 at the near plane and 0 at the far one
// (the title's own depth where it is inverted, else 1 - depth), so "farther" is "smaller" in every comparison.
//
// passes: 1 prep (B's motion dilated by nearest depth), 0 clear (keys and level 0, before each generated frame),
// 2 scatter keys (B's texels to time t, 2x2 footprint, the nearest wins), 3 scatter motion (the winners),
// 4 pyramid down (farthest valid child), 5 pyramid up (holes take the parent), 6 resolve at the picture's size.
//
// MVFG_FINE is a second form of passes 0, 2, 3 and 6 (XIAOHU_NATIVE_MVFG_FINE); without it the code is what it was.
//
// With XIAOHU_NATIVE_MVFG_FEWER_PASSES pass 8 stands for three of pass 4, and pass 9 for all of pass 5 and for 6 (in either
// form): the resolve looks a hole's motion up in the levels itself. The picture is the same. (7 is mvfg_depth.hlsl.)

cbuffer Constants : register(b0)
{
    uint2 rsz;      // the size of B's motion and depth in use (render pixels)
    uint2 rszA;     // A's
    uint2 osz;      // the picture's size
    float2 vscale;  // B's motion vectors to render pixels
    float2 vscaleA; // A's motion vectors in B's render-pixel grid
    float t;        // this generated frame's time, 0 (A) to 1 (B)
    uint level;     // passes 4 and 5: the finer level of the two; 8: the level it reads
    uint flags;
    float nearp;    // the near and far plane distances
    float farp;
    uint tail;       // where the two counters behind the keys are, and behind them what F_ARM keeps
    float2 jitterB;  // a place of the picture is this far on in B's depth and motion, render pixels
    float2 jitterA;  // and in A's
    float white;     // the interface's white as the pictures are stored: 1, or in HDR what its nits are there
};

// flags
#define F_DEPTH_INVERTED 1u
#define F_HDR 2u       // the picture is linear scRGB (half float), not display-encoded
#define F_SHOW_B 4u    // no history (first frame, reset): the generated frame is B
#define F_NOGAP 8u
#define F_NOEDGE 16u
#define F_NOSHADE 32u
#define F_NOCORE 64u
#define F_NOBOTH 128u
#define F_MVFLIP 256u  // the title's vectors point the other way
#define F_NOFRINGE 0x80000000u
#define F_BARE 512u    // the frames are without the title's interface, withInterface is B with it (MVFG_FINE)
// Mends, each to be asked for (XIAOHU_NATIVE_MVFG_MENDS). Without them the picture is what it was.
#define F_BAND 2048u   // shading that stays in place is kept up to the line where B leaves the frame, and past it
#define F_CHANCE 4096u // one pixel alike by chance in A and B is no overlay
// (The rest in the resolve of MVFG_FINE only.)
#define F_SMEAR 8192u  // a sample in the motion blur of a near thing is left to the other frame
#define F_TRIED 16384u // another motion is taken only if A shows its thing too
#define F_DARK 32768u  // shading that stays in place is told from the ground in a dark picture too
#define F_LIGHT 131072u // a shadow and a glow beside a thing that stands on the screen (a car) stay whole while the road goes under them
#define F_NO_LVL0_CLEAR 0x400000u // pass 0 leaves level 0 alone; readers check keys != 0

Texture2D<float4> frameA : register(t0);
Texture2D<float4> frameB : register(t1);
Texture2D<float4> depthB : register(t2);
Texture2D<float4> mvB : register(t3);
Texture2D<float4> depthA : register(t4);
Texture2D<float4> mvA : register(t5);
Texture2D<float4> withInterface : register(t6);
RWTexture2D<float4> dil : register(u0);
RWBuffer<uint> keys : register(u1);
RWTexture2D<float4> lvl[7] : register(u2);
RWTexture2D<float4> outImg : register(u9);
SamplerState linearClamp : register(s0);

float rz_of(float d) { return (flags & F_DEPTH_INVERTED) != 0u ? d : 1.0 - d; }
float meters(float rz)
{
    const float n = min(nearp, farp), f = max(nearp, farp);
    const float far_inf = n / max(rz, 1e-9);
    const float finite = n * f / (n + max(rz, 0.0) * (f - n));
    return rz <= 0.0 ? 1e5 : ((f > 1e6 || f <= n) ? far_inf : finite);
}
float2 mv_of(Texture2D<float4> tex, int2 q, float2 s)
{
    const float2 m = tex.Load(int3(q, 0)).xy * s;
    return (flags & F_MVFLIP) != 0u ? -m : m;
}
float rzB(int2 q) { return rz_of(depthB.Load(int3(clamp(q, int2(0, 0), int2(rsz) - 1), 0)).x); }
float rzA(int2 q) { return rz_of(depthA.Load(int3(clamp(q, int2(0, 0), int2(rszA) - 1), 0)).x); }
float2 mB(int2 q) { return mv_of(mvB, clamp(q, int2(0, 0), int2(rsz) - 1), vscale); }
float2 mA(int2 q) { return mv_of(mvA, clamp(q, int2(0, 0), int2(rszA) - 1), vscaleA); }

// The part of a level in use: the textures can be larger, made for a larger picture before, and hold its texels there.
uint2 level_of(uint l) { return max((rsz + (1u << l) - 1u) >> l, 1u); }

// The sixth mend: what A shows whole and B hides in part (a forearm that swings behind the body) is carried on by its own
// motion, not cut along B's outline. In the form of MVFG_FINE only, and only by its name.
#define F_ARM 65536u

#if PASS == 1 // ---------------- prep: dilate B's motion by nearest depth ----------------
[numthreads(8, 8, 1)] void main(uint3 id : SV_DispatchThreadID)
{
    const int2 o = int2(id.xy);
    if (o.x >= int(rsz.x) || o.y >= int(rsz.y))
        return;
    // F_ARM, a second time over the texels, with level 1: to each texel of A the nearest depth of B's that was there. (0:
    // none was, B hides or has lost it. 1: the sky.)
    [branch] if (level != 0u)
    {
        const float z = rzB(o);
        const float4 d = dil[o];
        const float2 back = d.w > 0.5 && z > 0.0 && z > d.z * 0.9 ? d.xy : mB(o);
        if (!(z >= 0.0) || !isfinite(z) || !all(isfinite(back)))
            return;
        const uint bits = z > 0.0 ? max(asuint(z), 1u) : 1u;
        const int2 f = int2(floor((float2(o) + 0.5 - jitterB + back) * (float2(rszA) / float2(rsz)) + jitterA - 0.5));
        for (int j = 0; j < 4; ++j)
        {
            const int2 q = f + int2(j & 1, j >> 1);
            if (q.x < 0 || q.y < 0 || q.x >= int(rszA.x) || q.y >= int(rszA.y))
                continue;
            const uint i = tail + 2u + uint(q.y) * rszA.x + uint(q.x);
            if (keys[i] < bits)
            {
                uint was;
                InterlockedMax(keys[i], bits, was);
            }
        }
        return;
    }
    if ((flags & F_ARM) != 0u && o.x < int(rszA.x) && o.y < int(rszA.y))
        keys[tail + 2u + uint(o.y) * rszA.x + uint(o.x)] = 0u;
    const int2 DIRS[8] = { int2(1, 0), int2(1, 1), int2(0, 1), int2(-1, 1), int2(-1, 0), int2(-1, -1), int2(0, -1), int2(1, -1) };
    float bd = -1.0, fd = 1e30;
    int2 bq = o;
    for (int dy = -1; dy <= 1; ++dy)
        for (int dx = -1; dx <= 1; ++dx)
        {
            const int2 q = o + int2(dx, dy);
            const float d = rzB(q);
            if (d > bd)
            {
                bd = d;
                bq = q;
            }
            if (dx != 0 || dy != 0)
                fd = min(fd, max(d, 0.0));
        }
    float2 bm = bd > -1.0 ? mB(bq) : float2(0.0, 0.0);
    // An object's edge texels carry a mix of its motion and the background's; they scattered half-way into the gap
    // beside it as a streak in the object's color. Where something clearly farther is within 2 texels, take, of the
    // texels about as near as the nearest, the one whose motion differs most from that farther thing's.
    if (bd > 0.0 && (flags & F_NOEDGE) == 0u)
    {
        for (int k = 0; k < 8; ++k)
            fd = min(fd, max(rzB(o + DIRS[k] * 2), 0.0));
        [branch] if (meters(fd) > meters(bd) * 1.2 + 0.1)
        {
            // (Of several as far the first in this order.)
            int2 fq = o;
            for (int i = 16; i > 0; --i)
            {
                const int2 q = o + DIRS[(i - 1) & 7] * (1 + ((i - 1) >> 3));
                if (max(rzB(q), 0.0) == fd)
                    fq = q;
            }
            const float2 fm = mB(fq);
            float best = -1.0;
            for (int j = 0; j < 17; ++j)
            {
                const int2 q = o + (j == 0 ? int2(0, 0) : DIRS[(j - 1) & 7] * (1 + ((j - 1) >> 3)));
                if (rzB(q) > bd * 0.9)
                {
                    const float2 m = mB(q);
                    const float e = length(m - fm);
                    if (e > best)
                    {
                        best = e;
                        bm = m;
                    }
                }
            }
        }
    }
    dil[o] = float4(bm, max(bd, 0.0), 1.0);
}
#elif PASS == 0 // ---------------- clear: keys and level 0 ----------------
[numthreads(8, 8, 1)] void main(uint3 id : SV_DispatchThreadID)
{
    const int2 o = int2(id.xy);
    if (o.x >= int(rsz.x) || o.y >= int(rsz.y))
        return;
    keys[uint(o.y) * rsz.x + uint(o.x)] = 0u;
#ifdef MVFG_FINE
    if (all(o == int2(0, 0)))
    {
        keys[tail] = 0u;
        keys[tail + 1u] = 0u;
    }
#endif
    if ((flags & F_NO_LVL0_CLEAR) == 0u)
        lvl[0][o] = float4(0.0, 0.0, 0.0, 0.0);
}
#elif PASS == 2 || PASS == 3 // ---------------- scatter: B's texels to their place at time t ----------------
void splat(float2 pos, uint key, float4 v)
{
    const int2 f = int2(floor(pos));
    for (int j = 0; j < 4; ++j)
    {
        const int2 q = f + int2(j & 1, j >> 1);
#ifdef MVFG_EXACT_SPLAT
        // A centre landing has no coverage in the next texel on that axis.
        // Both scatter passes must elect and write the same footprint.
        if (((j & 1) != 0 && pos.x == float(f.x)) || ((j >> 1) != 0 && pos.y == float(f.y)))
            continue;
#endif
        if (q.x < 0 || q.y < 0 || q.x >= int(rsz.x) || q.y >= int(rsz.y))
            continue;
        const uint i = uint(q.y) * rsz.x + uint(q.x);
#if PASS == 2
        // (Who sees somebody nearer there already need not ask: a key only grows.)
        if (keys[i] < key)
        {
            uint was;
            InterlockedMax(keys[i], key, was);
        }
#else
        if (keys[i] == key)
            lvl[0][q] = v;
#endif
    }
}
#ifdef MVFG_FINE
// The nearest depth of B's that was at texel q of A, as pass 1 left it.
uint seen_at(int2 q)
{
    q = clamp(q, int2(0, 0), int2(rszA) - 1);
    return keys[tail + 2u + uint(q.y) * rszA.x + uint(q.x)];
}
// Whether a thing of A at `zA` stood clearly before that: B has lost it.
bool lost(float zA, uint seen) { return zA < meters(asfloat(seen)) * 0.78 - 0.15; }
// F_ARM: A's texel o to its place at time t by its own motion, if it belongs to a thing that B has lost and before whose
// place B sees the background. (A thing that only moves otherwise than in the frame before is found by B's motion, which is
// that of this very step: it is not lost.) Its key is one band behind B's and says 0 where B's says how slow, which is 1 at
// the least: whatever of B is about as near wins, and the last pass knows whose texel it is.
void carry(int2 o)
{
    if (o.x >= int(rszA.x) || o.y >= int(rszA.y))
        return;
    const float z = rzA(o), zA = meters(z);
    if (!(z > 0.0) || !isfinite(z))
        return;
    uint seen = seen_at(o);
    // (Nearly every texel ends here.)
    if (!lost(zA, seen))
        return;
    // Not beside something that B still has: the edges of the two frames never fall on the same texels.
    for (int e = 0; e < 25; ++e)
        seen = max(seen, seen_at(o + int2(e % 5, e / 5) - 2));
    if (!lost(zA, seen))
        return;
    // Not hair, leaves, wires and fences, whose texels come and go with the jitter.
    int solid = 0;
    for (int s = 0; s < 4; ++s)
    {
        const int2 way = s == 0 ? int2(1, 0) : s == 1 ? int2(-1, 0) : s == 2 ? int2(0, 1) : int2(0, -1);
        solid += meters(rzA(o + way)) < zA * 1.2 + 0.1 ? 1 : 0;
    }
    if (solid < 3)
        return;
    // Where B hides the place as well, only the rest of a thing that is cut there. The ground that went behind something, or
    // out of the frame, is a gap as before, and the last pass knows what to do with it.
    if (seen == 0u)
    {
        bool cut_off = false;
        for (int k = 0; k < 16; ++k)
        {
            const int2 way = (k & 3) == 0 ? int2(1, 0) : (k & 3) == 1 ? int2(-1, 0) : (k & 3) == 2 ? int2(0, 1) : int2(0, -1);
            const int2 n = o + way * (3 << (k >> 2));
            const uint there = seen_at(n);
            const float zn = meters(rzA(n));
            cut_off = cut_off || (there != 0u && abs(zn - zA) < zA * 0.2 && lost(zn, there));
        }
        if (!cut_off)
            return;
    }
    // Not what leaves the frame: near the camera a thing goes up to three times as far as in the frame before.
    const float2 m = mA(o), at = (float2(o) + 0.5 - jitterA) * (float2(rsz) / float2(rszA)), to = at - 3.0 * m;
    const int band = clamp(int(floor((log2(z) + 40.0) * 3.8018)), 0, 255) - 1;
    if (all(isfinite(m)) && all(to >= 0.0) && all(to < float2(rsz)) && band > 0)
        splat(at - t * m - 0.5, (uint(band) << 24) | ((uint(o.y) & 255u) << 8) | (uint(o.x) & 255u), float4(m, z, 1.0));
}
#endif
[numthreads(8, 8, 1)] void main(uint3 id : SV_DispatchThreadID)
{
    const int2 o = int2(id.xy);
    if (o.x >= int(rsz.x) || o.y >= int(rsz.y))
        return;
#if defined(MVFG_FINE) && PASS == 2
    // One texel of 64: does A have B's surface where the motion says it was? (Those that were outside
    // the frame are not asked.) Behind a cut few do, whether the title says it cut or not, and a frame between the two
    // pictures would be a morph of both.
    if (all((id.xy & 7u) == 3u))
    {
        const float2 at = float2(o) + 0.5 - jitterB, from = (at + mB(o)) / float2(rsz);
        if (all(from >= 0.0) && all(from < 1.0))
        {
            uint was;
            InterlockedAdd(keys[tail + 1u], 1u, was);
            const float zB = meters(rzB(o)), zA = meters(rzA(int2(floor(from * float2(rszA) + jitterA))));
            const float3 a = frameA.SampleLevel(linearClamp, from, 0.0).rgb;
            const float3 b = frameB.SampleLevel(linearClamp, at / float2(rsz), 0.0).rgb;
            const float3 d = abs(a - b) / max(max(a, b), 0.15);
            if (zA > zB * 0.7 - 0.5 && zA < zB * 1.5 + 1.0 && max(d.r, max(d.g, d.b)) < 0.35)
                InterlockedAdd(keys[tail], 1u, was);
        }
    }
#endif
#ifdef MVFG_FINE
    [branch] if ((flags & F_ARM) != 0u)
        carry(o);
#endif
    const float4 v = dil[o];
    if (v.w < 0.5)
        return;
    // The nearest texel wins a place, but depth is B's, and the road just behind a car has come nearer since the time
    // being generated: depths within 20 % tie (log steps), and of those the slower texel wins - what stands still on
    // screen is what was in front.
    uint key = 1u; // the sky (depth 0) still counts
    if (v.z > 0.0)
    {
        const int q = max(int(floor((log2(v.z) + 40.0) * 3.8018)), 0); // 1 / log2(1.2)
        key = ((uint(q) << 8) | uint(255 - min(int(length(v.xy)), 255))) + 1u;
    }
#ifdef MVFG_FINE
    // Texels of one band and one speed had one key, and all of them wrote: which was last changed from frame to frame,
    // and outlines shimmered. The rest of the key is the texel's own place (its low bits: two that far apart do not
    // land together), so one wins. Never 0, which is a hole.
    const uint band = v.z > 0.0 ? (key - 1u) >> 8 : 0u;
    const uint slow = v.z > 0.0 ? ((key - 1u) & 255u) : 255u;
    key = (band << 24) | (max(slow, 1u) << 16) | ((uint(o.y) & 255u) << 8) | (uint(o.x) & 255u);
    splat(float2(o) - jitterB + (1.0 - t) * v.xy, key, float4(v.xy, v.z, 1.0));
#else
    splat(float2(o) + (1.0 - t) * v.xy, key, float4(v.xy, v.z, 1.0));
#endif
}
#elif PASS == 4 // ---------------- pyramid down: each cell = its farthest valid child ----------------
[numthreads(8, 8, 1)] void main(uint3 id : SV_DispatchThreadID)
{
    const uint2 finer = level_of(level), coarser = level_of(level + 1u);
    const int2 o = int2(id.xy);
    if (o.x >= int(coarser.x) || o.y >= int(coarser.y))
        return;
    float4 best = float4(0.0, 0.0, 0.0, 0.0);
    float bd = 1e30;
    for (int j = 0; j < 4; ++j)
    {
        const int2 q = o * 2 + int2(j & 1, j >> 1);
        if (q.x >= int(finer.x) || q.y >= int(finer.y))
            continue;
        if (level == 0u && (flags & F_NO_LVL0_CLEAR) != 0u && keys[uint(q.y) * rsz.x + uint(q.x)] == 0u)
            continue;
        const float4 v = lvl[level][q];
        if (v.w > 0.5 && v.z < bd)
        {
            bd = v.z;
            best = v;
        }
    }
    lvl[level + 1][o] = best;
}
#elif PASS == 5 // ---------------- pyramid up: a hole takes its parent ----------------
[numthreads(8, 8, 1)] void main(uint3 id : SV_DispatchThreadID)
{
    const uint2 finer = level_of(level), coarser = level_of(level + 1u);
    const int2 o = int2(id.xy);
    if (o.x >= int(finer.x) || o.y >= int(finer.y))
        return;
    const bool clear_skipped = level == 0u && (flags & F_NO_LVL0_CLEAR) != 0u;
    if (clear_skipped ? keys[uint(o.y) * rsz.x + uint(o.x)] != 0u : lvl[level][o].w > 0.5)
        return;
    const float4 p = lvl[level + 1][min(o / 2, int2(coarser) - 1)];
    if (p.w > 0.5)
        lvl[level][o] = float4(p.xyz, 1.0);
    else if (clear_skipped)
        lvl[level][o] = float4(0.0, 0.0, 0.0, 0.0);
}
#elif PASS == 8 // ---------------- pyramid down, three levels in one dispatch ----------------
// A thread to each cell of level + 3: it reads the 8x8 texels of `level` under it and writes the 16, 4 and 1 cells above
// them, each chosen from its children as pass 4 chooses it, in the same order. No two threads share a cell. What a level
// is given is carried on as it was read (level 0 stores no more digits than the others), so nothing is read again.
void take(float4 v, inout float4 best, inout float bd)
{
    if (v.w > 0.5 && v.z < bd)
    {
        bd = v.z;
        best = v;
    }
}
[numthreads(8, 8, 1)] void main(uint3 id : SV_DispatchThreadID)
{
    const uint2 s0 = level_of(level), s1 = level_of(level + 1u), s2 = level_of(level + 2u), s3 = level_of(level + 3u);
    if (any(id.xy >= s3))
        return;
    const bool check_keys = level == 0u && (flags & F_NO_LVL0_CLEAR) != 0u;
    float4 best3 = float4(0.0, 0.0, 0.0, 0.0);
    float bd3 = 1e30;
    for (uint a = 0u; a < 4u; ++a)
    {
        const uint2 c2 = id.xy * 2u + uint2(a & 1u, a >> 1);
        if (any(c2 >= s2))
            continue;
        float4 best2 = float4(0.0, 0.0, 0.0, 0.0);
        float bd2 = 1e30;
        for (uint b = 0u; b < 4u; ++b)
        {
            const uint2 c1 = c2 * 2u + uint2(b & 1u, b >> 1);
            if (any(c1 >= s1))
                continue;
            float4 best1 = float4(0.0, 0.0, 0.0, 0.0);
            float bd1 = 1e30;
            for (uint j = 0u; j < 4u; ++j)
            {
                const uint2 c0 = c1 * 2u + uint2(j & 1u, j >> 1);
                if (all(c0 < s0) && (!check_keys || keys[c0.y * rsz.x + c0.x] != 0u))
                    take(lvl[level][c0], best1, bd1);
            }
            lvl[level + 1u][c1] = best1;
            take(best1, best2, bd2);
        }
        lvl[level + 2u][c2] = best2;
        take(best2, best3, bd3);
    }
    lvl[level + 3u][id.xy] = best3;
}
#elif PASS == 6 || PASS == 9 // ---------------- resolve: the generated frame at time t ----------------
// The motion at texel q of the render size, a hole's from the pyramid: what pass 5 has carried down to level 0, or in
// pass 9 the finest level above that has any, which is the same. w is 0 where no level has.
float4 motion_at(int2 q)
{
#if PASS == 9
    float4 v = (flags & F_NO_LVL0_CLEAR) != 0u && keys[uint(q.y) * rsz.x + uint(q.x)] == 0u
        ? float4(0.0, 0.0, 0.0, 0.0)
        : lvl[0][q];
#else
    float4 v = lvl[0][q];
#endif
#if PASS == 9
    [branch] if (v.w < 0.5)
    {
        [unroll] for (uint l = 1u; l <= 6u; ++l)
        {
            [branch] if (v.w < 0.5)
                v = lvl[l][uint2(q) >> l];
        }
    }
#endif
    return v;
}
// Colors are worked on in "8-bit units", 0..255 of a display encoding (as stored for the title's 8-bit pictures, PQ
// for a linear HDR one), so every threshold means the same for each.
float3 pq_encode(float3 lin)
{
    const float3 y = pow(max(lin * (80.0 / 10000.0), 0.0), 0.1593017578);
    return pow((0.8359375 + 18.8515625 * y) / (1.0 + 18.6875 * y), 78.84375);
}
float3 pq_decode(float3 e)
{
    const float3 p = pow(max(e, 0.0), 1.0 / 78.84375);
    return pow(max(p - 0.8359375, 0.0) / (18.8515625 - 18.6875 * p), 1.0 / 0.1593017578) * (10000.0 / 80.0);
}
float4 enc(float4 c) { return (flags & F_HDR) != 0u ? float4(pq_encode(c.rgb) * 255.0, c.a) : c * 255.0; }
float4 fetch(Texture2D<float4> s, int2 q) { return enc(s.Load(int3(clamp(q, int2(0, 0), int2(osz) - 1), 0))); }
float4 bilinear(Texture2D<float4> s, float2 q) { return enc(s.SampleLevel(linearClamp, q / float2(osz), 0.0)); }
float3 lp5(Texture2D<float4> s, float2 q)
{
    const int2 c = int2(q);
    float3 a = float3(0.0, 0.0, 0.0);
    for (int k = 0; k < 5; ++k)
    {
        const int2 off = k == 0 ? int2(0, 0) : int2((k & 1) != 0 ? 8 : -8, k > 2 ? 8 : -8);
        a += fetch(s, c + off).rgb;
    }
    return a / 5.0;
}
float4 out_of(float3 c, float a)
{
    if ((flags & F_HDR) != 0u)
        return float4(pq_decode(c / 255.0), a);
    return float4(saturate(c / 255.0), a / 255.0);
}
// is a texel next to this one clearly nearer than zP? (a background sample taken right beside something nearer
// carries its color: soft edges)
bool near_edge(bool inA_, int2 q, float zP)
{
    for (int k = 0; k < 4; ++k)
    {
        const int2 n = q + (k == 0 ? int2(1, 0) : k == 1 ? int2(-1, 0) : k == 2 ? int2(0, 1) : int2(0, -1));
        if (meters(inA_ ? rzA(n) : rzB(n)) < zP * 0.8 - 0.1)
            return true;
    }
    return false;
}
// Whether, of the four places 2 px from `p`, at least three changed by less than `within` from A to B.
bool stays_around(int2 p, float within)
{
    int ns = 0;
    for (int k = 0; k < 4; ++k)
    {
        const int2 n = p + (k == 0 ? int2(2, 0) : k == 1 ? int2(-2, 0) : k == 2 ? int2(0, 2) : int2(0, -2));
        const float3 dn = abs(fetch(frameA, n).rgb - fetch(frameB, n).rgb);
        ns += max(dn.r, max(dn.g, dn.b)) < within ? 1 : 0;
    }
    return ns >= 3;
}
// Whether the place of B that the motion `m` (render pixels) brings to the pixel centre `c` is outside the frame.
bool from_outside(float2 c, float2 m)
{
    const float2 q = c / float2(osz) * float2(rsz) - (1.0 - t) * m;
    return !(all(q >= float2(0.0, 0.0)) && all(q < float2(rsz)));
}
#ifndef MVFG_FINE
[numthreads(8, 8, 1)] void main(uint3 id : SV_DispatchThreadID)
{
    const int2 p = int2(id.xy);
    if (p.x >= int(osz.x) || p.y >= int(osz.y))
        return;
    if ((flags & F_SHOW_B) != 0u)
    {
        outImg[p] = frameB.Load(int3(p, 0));
        return;
    }
    const float2 sc = float2(osz) / float2(rsz);
    const float2 scA = float2(osz) / float2(rszA);
    const int2 r = clamp(int2(float2(p) / sc), int2(0, 0), int2(rsz) - 1);
    float4 v = motion_at(r);
    // no motion found at any pyramid level (a band wider than the coarsest cell where the scene enters the frame while
    // turning): B's own motion here
    if (v.w < 0.5)
        v = float4(mB(r), rzB(r), 1.0);
    // (F_BAND: B's last texels reach past the line where B leaves the frame. That is as good as a gap.)
    const bool band = (flags & F_BAND) != 0u;
    const bool hole = keys[uint(r.y) * rsz.x + uint(r.x)] == 0u || (band && from_outside(float2(p) + 0.5, v.xy));
    // A gap because B's part has left the frame, not because something covers it (at speed: a line and a box along the
    // bottom and right): B's own motion continued past the frame edge, followed back to the last place inside the frame.
    bool offB = false;
    if (hole && (flags & F_NOCORE) == 0u)
    {
        float2 M = v.xy;
        const float2 pr = (float2(p) + 0.5) / sc, rlim = float2(rsz);
        for (int it = 0; it < 4 && !offB; ++it)
        {
            const float2 d = (1.0 - t) * M;
            float2 q = pr - d;
            const bool out_ = !(all(q >= float2(0.0, 0.0)) && all(q < rlim));
            if (out_)
            {
                float s = 1.0;
                if (q.x < 0.5)
                    s = min(s, (pr.x - 0.5) / max(d.x, 1e-3));
                if (q.x > rlim.x - 0.5)
                    s = min(s, (pr.x - (rlim.x - 0.5)) / min(d.x, -1e-3));
                if (q.y < 0.5)
                    s = min(s, (pr.y - 0.5) / max(d.y, 1e-3));
                if (q.y > rlim.y - 0.5)
                    s = min(s, (pr.y - (rlim.y - 0.5)) / min(d.y, -1e-3));
                q = pr - max(s, 0.0) * d;
            }
            const int2 iq = clamp(int2(q), int2(0, 0), int2(rsz) - 1);
            const float2 n = mB(iq);
            if (out_ && length(n - M) < 0.25 * length(M) + 2.0)
            {
                offB = true;
                v.xyz = float3(n, rzB(iq));
            }
            M = n;
        }
    }
    // A gap (nothing of B lands here: it was hidden in B, so it is background). The pyramid's fill often hands it the
    // motion of the object that left, a block-shaped ghost beside the character on camera turns. Candidates: that fill,
    // then A's own motion followed to this place; a candidate is valid when A, where it lands, moves the way it
    // assumes; of the valid ones the farthest wins.
    if (hole && !offB && (flags & F_NOGAP) == 0u)
    {
        float2 cm = v.xy;
        float3 best = v.xyz, near_ = v.xyz;
        float best_z = -1.0, near_r = 1e30;
        for (int it = 0; it < 5; ++it)
        {
            const float2 q = ((float2(p) + 0.5) / sc + t * cm) * (sc / scA);
            const bool in_ = all(q >= float2(0.0, 0.0)) && all(q < float2(rszA));
            const int2 iq = clamp(int2(q), int2(0, 0), int2(rszA) - 1);
            const float2 am = mA(iq);
            const float ad = rzA(iq);
            const float rr = length(am - cm);
            if (in_ && rr < near_r)
            {
                near_r = rr;
                near_ = float3(cm, ad);
            }
            if (in_ && rr < max(2.0, 0.25 * length(cm)) && meters(ad) > best_z)
            {
                best_z = meters(ad);
                best = float3(cm, ad);
            }
            cm = am;
        }
        v.xyz = best_z >= 0.0 ? best : near_;
    }
    const float2 m = v.xy * sc;
    const float2 c = float2(p) + 0.5;
    const float2 qA = c + t * m;
    const float2 qB = c - (1.0 - t) * m;
    const float4 cA = bilinear(frameA, qA);
    const float4 cB = bilinear(frameB, qB);
    const float2 lim = float2(osz);
    const bool inA = all(qA >= float2(0.0, 0.0)) && all(qA < lim);
    const bool inB = all(qB >= float2(0.0, 0.0)) && all(qB < lim);
    bool visA = inA;
    float softA = 1.0; // A's share, lowered step by step as A's own motion disagrees (a hard switch showed as outlines)
    float2 mA_land = float2(1e4, 1e4); // A's own motion where the A sample lands (unknown: huge)
    const bool visB0 = !hole && inB;
    if (visA)
    {
        // is the point hidden in A by something nearer, or did A show something much farther there?
        const int2 ra = clamp(int2(qA / scA), int2(0, 0), int2(rszA) - 1);
        mA_land = mA(ra);
        const float zA = meters(rzA(ra)), zP = meters(v.z);
        // the far limit grows with the motion: a road rushing at the camera is 2-3 m farther in A than in B
        const float far_k = (flags & F_NOCORE) == 0u ? length(m) / 150.0 : 0.0;
        visA = zA > zP * 0.97 - 0.05 && zA < zP * (1.3 + far_k) + 1.0;
        // a car's bumper and the road under it are almost equally far: compare A's own motion there too
        if (visA && visB0)
        {
            const float lim_m = max(4.0, 0.6 * length(v.xy));
            softA = 1.0 - saturate((length(mA_land - v.xy) - lim_m) / (0.5 * lim_m));
        }
    }
    const float dA0 = rzA(int2(float2(p) / scA));
    bool visB = visB0;
    // the character's outline as a hairline in the sky on both sides on camera turns: one sample lands right beside
    // the character in its frame and carries the soft edge; the other frame has a clean sample: use that one alone
    if (visA && visB && (flags & F_NOFRINGE) == 0u)
    {
        const float zE = meters(v.z);
        const bool eA = near_edge(true, int2(qA / scA), zE);
        const bool eB = near_edge(false, int2(qB / sc), zE);
        if (eA && !eB)
            visA = false;
        else if (eB && !eA)
            visB = false;
    }
    // near the edge of the frame a sample fades out, so the line where one frame stops having the scene does not show
    const float few = (flags & F_NOCORE) == 0u ? 200.0 : 48.0;
    const float fA = saturate(min(min(qA.x, lim.x - qA.x), min(qA.y, lim.y - qA.y)) / few);
    const float fB = saturate(min(min(qB.x, lim.x - qB.x), min(qB.y, lim.y - qB.y)) / few);
    const float shA = visA ? (1.0 - t) * softA * max(fA, 0.02) : 0.0;
    const float shB = visB ? t * max(fB, 0.02) : 0.0;
    // neither usable: if only one of the two samples is inside the frame, take that one
    const float wNone = inA != inB ? (inA ? 1.0 : 0.0) : 1.0 - t;
    const float wA = (shA + shB) > 0.0 ? shA / (shA + shB) : wNone;
    float4 o = cA * wA + cB * (1.0 - wA);
    const float4 a0 = fetch(frameA, p), b0 = fetch(frameB, p);
    const float3 dd = abs(a0.rgb - b0.rgb);
    const float du = max(dd.r, max(dd.g, dd.b));
    // Shading that stays in place on screen while the ground under it moves (the car's shadow, its contact strip): the
    // title's motion is the ground's, so the warp carries lit road into the shadow and the dark strip down the road.
    // Where only one frame gives the sample, or the two disagree, and the same place is about equally bright in both
    // real frames, take that place itself.
    if ((flags & F_NOSHADE) == 0u)
    {
        bool want = false;
        float kdis = 1.0;
        // (F_BAND: where the frame's edge has left one of them under a twentieth the rule goes on. It ended there, some
        // pixels before the line where the next one begins, and at speed a strip of moved road stood between them.)
        const bool faded = band && (wA >= 0.95 || (fA < 1.0 && softA >= 1.0));
        if (visA && visB && ((wA > 0.05 && wA < 0.95) || faded) && (flags & (F_NOCORE | F_NOBOTH)) == 0u)
        {
            const float3 dw3 = abs(cA.rgb - cB.rgb);
            kdis = saturate((max(dw3.r, max(dw3.g, dw3.b)) - 10.0) / 10.0);
            if (min(fA, fB) < 1.0)
                kdis = max(kdis, saturate((abs(wA - 0.5) * 2.0 - 0.1) / 0.8));
            want = kdis > 0.0;
        }
        else if (wA <= 0.05 && !hole && inA && inB)
            want = length(mA_land) * sc.x < 16.0;
        else if (wA >= 0.95 && hole && inA)
        {
            want = !inB;
            if (inB)
            {
                const float2 mBq = mB(int2(qB / sc));
                want = length(mBq - v.xy) < 0.35 * length(v.xy) + 2.0;
                // B moves faster there than the guess: followed with B's own motion, this place is past the frame edge
                if (!want && (flags & F_NOCORE) == 0u)
                {
                    const float2 u = c - (1.0 - t) * mBq * sc;
                    want = !(all(u >= float2(0.0, 0.0)) && all(u < lim));
                }
            }
        }
        if (want)
        {
            const float3 A0 = lp5(frameA, float2(p)), B0 = lp5(frameB, float2(p));
            const float3 d0 = abs(A0 - B0);
            const float kst = kdis * (1.0 - saturate((max(d0.r, max(d0.g, d0.b)) - 6.0) / 6.0));
            if (kst > 0.0 && (flags & F_NOCORE) == 0u)
                o.rgb = lerp(o.rgb, a0.rgb * (1.0 - t) + b0.rgb * t, kst);
            else if (kst > 0.0)
            {
                const float3 Aw = lp5(frameA, qA), Bw = lp5(frameB, qB);
                o.rgb = clamp(o.rgb + kst * ((A0 * (1.0 - t) + B0 * t) - (Aw * wA + Bw * (1.0 - wA))), 0.0, 255.0);
            }
        }
    }
    // B's part is past the frame edge and A, where the sample lands, shows something that stands still on screen (the
    // car): neither frame has this place, so the same place in both
    if (offB && inA && length(mA_land) * sc.x < 24.0 && length(mA_land - v.xy) > 0.6 * length(v.xy))
        o = a0 * (1.0 - t) + b0 * t;
    // a thin near thing (a pole, a wire) passing between its places in A and B: both frames show the far background
    const float z0 = min(meters(dA0), meters(rzB(r)));
    const bool thin = visA && visB && z0 > 15.0 && meters(v.z) < z0 * 0.9;
    // text that is not in the title's interface plane (subtitles): the place and at least three of its four neighbors
    // 2 px away unchanged between A and B
    bool text_here = false;
    if (du < 2.5 && length(m) > 2.0 && !thin)
    {
        int ns = 0;
        for (int k = 0; k < 4; ++k)
        {
            const int2 n = p + (k == 0 ? int2(2, 0) : k == 1 ? int2(-2, 0) : k == 2 ? int2(0, 2) : int2(0, -2));
            const float3 dn = abs(fetch(frameA, n).rgb - fetch(frameB, n).rgb);
            ns += max(dn.r, max(dn.g, dn.b)) < 2.5 ? 1 : 0;
        }
        text_here = ns >= 3;
    }
    if (text_here)
        o = (a0 + b0) * 0.5;
    // overlays the vectors do not describe: both warped samples valid but clearly disagreeing while the same place
    // barely changed -> the same place
    else if (visA && visB && !thin)
    {
        const float3 dwv = abs(cA.rgb - cB.rgb);
        const float dw = max(dwv.r, max(dwv.g, dwv.b));
        [branch] if (du < 0.25 * dw && du < 24.0 && dw > 48.0)
        {
            bool overlay = true;
            [branch] if ((flags & F_CHANCE) != 0u)
                overlay = stays_around(p, min(0.25 * dw, 24.0));
            if (overlay)
                o = a0 * (1.0 - t) + b0 * t;
        }
    }
    outImg[p] = out_of(o.rgb, b0.a);
}
#else // MVFG_FINE
// The resolve written for three pictures out of two as well as for one in the middle (XIAOHU_NATIVE_MVFG_FINE), and
// tuned on recorded frames against the true ones between them. What differs from the form above:
// - the frame's edge: the shares are measured against what THIS time gives A and B, not against a half and a half (at
//   3x half the picture was a third to a half unmoved);
// - depth and motion are read where the picture shows them: they are drawn with the frame's jitter, it is not;
// - where a motion brings two different things from A and B, the ones around it are tried;
// - the place itself is taken only where something is known to stand there, not where two places are plain and alike:
//   poles before a wall and marks on a road vanished;
// - letters keep their shape and leave none of it beside them;
// - a sharper sample.
#define SOFT 0.5       // of what the motion brings: a change of the place itself that a letter's soft edge may have
#define SHARP_FROM 0.4 // a sample's share from which it is read sharply
#define TRY_FROM 12.0  // A and B differ by this much: other motions are tried
#define TRY_SHARE 0.35 // and taken if they leave less than this of it

float largest(float3 c) { return max(c.r, max(c.g, c.b)); }
// The texel of B's and of A's depth and motion that shows a place given in render pixels.
int2 texelB(float2 q) { return int2(floor(q + jitterB)); }
int2 texelA(float2 q) { return int2(floor(q + jitterA)); }

// Catmull-Rom in five reads, held to what they and the bilinear sample show. A generated frame is a resampled one, and
// beside the sharp real frames its softness was a pulse.
float4 cubic(Texture2D<float4> s, float2 q, float4 plain)
{
    const float2 mid = floor(q - 0.5) + 0.5, f = q - mid;
    const float2 w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    const float2 w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    const float2 w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    const float2 w3 = f * f * (-0.5 + 0.5 * f);
    const float2 w12 = w1 + w2, at12 = mid + w2 / w12;
    float4 sum = bilinear(s, at12) * (w12.x * w12.y);
    float total = w12.x * w12.y;
    const float2 at[4] = { float2(at12.x, mid.y - 1.0), float2(at12.x, mid.y + 2.0), float2(mid.x - 1.0, at12.y), float2(mid.x + 2.0, at12.y) };
    const float by[4] = { w12.x * w0.y, w12.x * w3.y, w0.x * w12.y, w3.x * w12.y };
    float4 lo = plain, hi = plain;
    for (int k = 0; k < 4; ++k)
    {
        const float4 c = bilinear(s, at[k]);
        sum += c * by[k];
        total += by[k];
        lo = min(lo, c);
        hi = max(hi, c);
    }
    return clamp(sum / total, lo, hi);
}

// The generated color `o` as it is written. Where the title draws its interface into the picture itself, the frames
// given here are without it (F_BARE), and B with it tells what it adds: the least share of it that explains the change
// (all of it for white letters, the true share for a dark or a light panel) goes over `o` as it went over B. In the
// values as they are stored, where the title blended them.
float4 shown(float4 o, int2 p, float4 b0)
{
    if ((flags & F_BARE) != 0u)
    {
        const float3 with_ = withInterface.Load(int3(p, 0)).rgb, b = frameB.Load(int3(p, 0)).rgb, up = with_ - b;
        const float3 share = max(up / max(max(white, largest(with_)) - b, 1e-5), -up / max(b, 1e-5));
        const float4 c = out_of(o.rgb, b0.a);
        return float4(max(with_ + (c.rgb - b) * (1.0 - saturate(largest(share))), 0.0), c.a);
    }
    return out_of(o.rgb, b0.a);
}

// Whether something stands at this pixel of the screen that the vectors do not describe (letters, a map): detail that
// is the same in A and B although the scene under it moved. Of a plain place that says nothing.
bool stands(int2 q, float within)
{
    const float3 a = fetch(frameA, q).rgb;
    if (largest(abs(a - fetch(frameB, q).rgb)) >= within)
        return false;
    float detail = 0.0;
    for (int k = 0; k < 4; ++k)
    {
        const int2 n = q + (k == 0 ? int2(1, 0) : k == 1 ? int2(-1, 0) : k == 2 ? int2(0, 1) : int2(0, -1));
        const float3 an = fetch(frameA, n).rgb;
        if (largest(abs(an - fetch(frameB, n).rgb)) < 2.5)
            detail = max(detail, largest(abs(an - a)));
    }
    return detail > 24.0;
}

// Whether the picture has nothing to do with the one before it: of the texels asked in the pass of the keys, under three
// in five are found again, or nearly all of them come from outside the frame. (On recorded turns nine in ten are, and
// half at most between two views of one car park.)
bool cut()
{
    const uint found = keys[tail], asked = keys[tail + 1u], all_ = (rsz.x / 8u) * (rsz.y / 8u);
    return found * 5u < asked * 3u || asked * 8u < all_;
}

bool inside(float2 q) { return all(q >= float2(0.0, 0.0)) && all(q < float2(osz)); }

// Whether A shows, where `n` (motion, depth) leads, something about as far as `n`: the limits of visA below. Where A has
// something nearer there, that its color is B's is chance, and the sample is thrown away behind it: bites of the road in
// the outline of a shirt.
bool thereA(float2 pr, float4 n)
{
    const float zA = meters(rzA(texelA((pr + t * n.xy) * float2(rszA) / float2(rsz)))), zn = meters(n.z);
    const float far_k = (flags & F_NOCORE) == 0u ? length(n.xy * float2(osz) / float2(rsz)) / 150.0 : 0.0;
    return zA > zn * 0.97 - 0.05 && zA < zn * (1.3 + far_k) + 1.0;
}

// Whether a sample of the background lies in the motion blur of something nearer: near_edge for blur, which reaches past
// the outline as far as that thing moves on the screen, and only along its way. (A car that stands on the screen has none,
// however fast the road goes under it.) `q`: a texel of A's or B's depth.
bool smeared(bool inA_, int2 q, float zP)
{
    for (int k = 0; k < 8; ++k)
    {
        const int reach = k < 4 ? 3 : 6;
        const int2 way = (k & 3) == 0 ? int2(1, 0) : (k & 3) == 1 ? int2(-1, 0) : (k & 3) == 2 ? int2(0, 1) : int2(0, -1);
        const int2 n = q + way * reach;
        [branch] if (meters(inA_ ? rzA(n) : rzB(n)) < zP * 0.8 - 0.1)
        {
            if (abs(dot(inA_ ? mA(n) : mB(n), float2(way))) > 3.0 * float(reach))
                return true;
        }
    }
    return false;
}

// How far A and B are from showing the same at the pixel centre `c` if it moves by `m` (render pixels).
float differ(float2 c, float2 m, float2 sc)
{
    const float2 qA = c + t * m * sc, qB = c - (1.0 - t) * m * sc;
    if (!inside(qA) || !inside(qB))
        return 1e3;
    return largest(abs(bilinear(frameA, qA).rgb - bilinear(frameB, qB).rgb));
}

// Whether what B, or A, has where the motion `m` brings the place `pr` (render pixels) from goes that way itself. If not,
// that is another thing, and what it looks like says nothing of this one.
bool alike(float2 own, float2 m) { return length(own - m) < max(0.75, 0.15 * length(m)); }
bool goesB(float2 pr, float2 m) { return alike(mB(texelB(pr - (1.0 - t) * m)), m); }
bool goesA(float2 pr, float2 m) { return alike(mA(texelA((pr + t * m) * float2(rszA) / float2(rsz))), m); }

// The light that came (or went) between A and B around a place: what the change has in common over a stretch wider than a line on the road.
// What goes with the car in the picture says nothing of the road's light and is left out.
float3 lit(float2 q, float2 sc, float2 scA)
{
    float3 lo = 1e3, hi = -1e3;
    float n = 0.0;
    [loop] for (int k = 0; k < 9; ++k)
    {
        const float an = 0.7853982 * float(k);
        const float2 u = q + (k == 8 ? float2(0.0, 0.0) : (k % 2 == 0 ? 44.0 : 22.0) * float2(cos(an), sin(an)));
        if (inside(u) && length(mA(texelA(u / scA))) * sc.x >= 16.0 && length(mB(texelB(u / sc))) * sc.x >= 16.0)
        {
            const float3 d = lp5(frameB, u) - lp5(frameA, u);
            lo = min(lo, d);
            hi = max(hi, d);
            n += 1.0;
        }
    }
    return n < 4.0 ? float3(0.0, 0.0, 0.0) : max(lo, 0.0) + min(hi, 0.0);
}

// How clear of a nearer thing that goes another way (the car, over the road) the place `q` of A or of B is: 0 at its outline, 1 from 120.0 pixels on.
float clear_of(bool ofA, float2 q, float2 m, float zP, float2 sc)
{
    float hit = 0.0;
    [loop] for (int k = 0; k < 24; ++k)
    {
        const float an = 2.3999632 * float(k);
        const float2 u = (q + 120.0 * sqrt((float(k) + 0.5) / 24.0) * float2(cos(an), sin(an))) / sc;
        const int2 at = ofA ? texelA(u) : texelB(u);
        const float2 own = ofA ? mA(at) : mB(at);
        const float z = meters(ofA ? rzA(at) : rzB(at));
        hit += length(own * sc - m) > 0.5 * length(m) && z < zP * 1.35 + 0.5 ? 1.0 : 0.0;
    }
    return saturate(1.0 - hit / 10.0);
}

[numthreads(8, 8, 1)] void main(uint3 id : SV_DispatchThreadID)
{
    const int2 p = int2(id.xy);
    if (p.x >= int(osz.x) || p.y >= int(osz.y))
        return;
    if ((flags & F_SHOW_B) != 0u)
    {
        if ((flags & F_BARE) != 0u)
            outImg[p] = withInterface.Load(int3(p, 0));
        else
            outImg[p] = frameB.Load(int3(p, 0));
        return;
    }
    const float4 a0 = fetch(frameA, p), b0 = fetch(frameB, p);
    // Behind a cut the nearer of the two pictures, no mixture.
    if (cut())
    {
        outImg[p] = shown(t < 0.5 ? a0 : b0, p, b0);
        return;
    }
    const float4 still = a0 * (1.0 - t) + b0 * t;
    const float du = largest(abs(a0.rgb - b0.rgb));
    const float2 c = float2(p) + 0.5, lim = float2(osz);
    const float2 sc = lim / float2(rsz), scA = lim / float2(rszA);
    const float2 pr = c / sc; // the pixel's centre: its corner is in another texel along many edges at 0.58
    const int2 r = clamp(int2(pr), int2(0, 0), int2(rsz) - 1);
    float4 v = motion_at(r);
    if (v.w < 0.5)
        v = float4(mB(texelB(pr)), rzB(texelB(pr)), 1.0);
    // (F_BAND: as above.)
    const bool band = (flags & F_BAND) != 0u;
    const uint key = keys[uint(r.y) * rsz.x + uint(r.x)];
    // (F_ARM: A's own texel, of a thing that B does not show.)
    const bool ofA = (flags & F_ARM) != 0u && key != 0u && ((key >> 16) & 255u) == 0u;
    // (F_LIGHT: of the road alone, not of such a thing.)
    // (In programs of its own: it is a quarter of the code, and who goes without it is not to pay for that.)
#ifdef MVFG_LIGHT
    const bool light = (flags & F_LIGHT) != 0u && !ofA;
#else
    const bool light = false;
#endif
    const bool hole = key == 0u || (band && !ofA && from_outside(c, v.xy));
    // As above: a gap because B's part has left the frame.
    bool offB = false;
    if (hole && (flags & F_NOCORE) == 0u)
    {
        float2 M = v.xy;
        const float2 rlim = float2(rsz);
        for (int it = 0; it < 4 && !offB; ++it)
        {
            const float2 d = (1.0 - t) * M;
            float2 q = pr - d;
            const bool out_ = !(all(q >= float2(0.0, 0.0)) && all(q < rlim));
            if (out_)
            {
                float s = 1.0;
                if (q.x < 0.5)
                    s = min(s, (pr.x - 0.5) / max(d.x, 1e-3));
                if (q.x > rlim.x - 0.5)
                    s = min(s, (pr.x - (rlim.x - 0.5)) / min(d.x, -1e-3));
                if (q.y < 0.5)
                    s = min(s, (pr.y - 0.5) / max(d.y, 1e-3));
                if (q.y > rlim.y - 0.5)
                    s = min(s, (pr.y - (rlim.y - 0.5)) / min(d.y, -1e-3));
                q = pr - max(s, 0.0) * d;
            }
            const int2 iq = texelB(q);
            const float2 n = mB(iq);
            if (out_ && length(n - M) < 0.25 * length(M) + 2.0)
            {
                offB = true;
                v.xyz = float3(n, rzB(iq));
            }
            M = n;
        }
    }
    // As above: a gap that was hidden in B.
    if (hole && !offB && (flags & F_NOGAP) == 0u)
    {
        float2 cm = v.xy;
        float3 best = v.xyz, near_ = v.xyz;
        float best_z = -1.0, near_r = 1e30;
        for (int it = 0; it < 5; ++it)
        {
            const float2 q = (pr + t * cm) * (sc / scA);
            const bool in_ = all(q >= float2(0.0, 0.0)) && all(q < float2(rszA));
            const int2 iq = texelA(q);
            const float2 am = mA(iq);
            const float ad = rzA(iq);
            const float rr = length(am - cm);
            if (in_ && rr < near_r)
            {
                near_r = rr;
                near_ = float3(cm, ad);
            }
            if (in_ && rr < max(2.0, 0.25 * length(cm)) && meters(ad) > best_z)
            {
                best_z = meters(ad);
                best = float3(cm, ad);
            }
            cm = am;
        }
        v.xyz = best_z >= 0.0 ? best : near_;
    }
    float4 cA = bilinear(frameA, c + t * v.xy * sc), cB = bilinear(frameB, c - (1.0 - t) * v.xy * sc);
    const float first = inside(c + t * v.xy * sc) && inside(c - (1.0 - t) * v.xy * sc) ? largest(abs(cA.rgb - cB.rgb)) : 1e3;
    // What stands on the screen, and samples that land on it: the other frame's alone.
    bool onA = false, onB = false;
    if (length(v.xy) * sc.x > 2.0)
    {
        const float soft = ofA ? 2.5 : clamp(SOFT * first, 2.5, 60.0);
        // (Where the motion brings the same as the place itself there is nothing to tell apart.)
        if (du < soft && largest(abs(cA.rgb * (1.0 - t) + cB.rgb * t - still.rgb)) > 2.5 && stands(p, soft))
        {
            outImg[p] = shown(still, p, b0);
            return;
        }
        // (Only where both land on the motion's own thing. Beside a leg that stands before the road one of them is the leg:
        // that explains the difference, and grains of the road that were alike by chance left dots of the leg on it.)
        if (!ofA && first > 24.0 && first < 1e3 && goesA(pr, v.xy) && goesB(pr, v.xy))
        {
            const bool a = stands(int2(c + t * v.xy * sc), soft), b = stands(int2(c - (1.0 - t) * v.xy * sc), soft);
            onA = a && !b;
            onB = b && !a;
        }
    }
    // Where the motion found takes A and B to different things, it is often not this place's: beside a silhouette it is
    // the near thing's, spread by a texel or two so that its soft edge moves with it. What B and A have where the pixel
    // comes from, and what is around, are tried, and the one A and B agree on best is kept.
    if (!hole && !ofA && !onA && !onB && first > TRY_FROM)
    {
        const int2 AROUND[8] = { int2(2, 0), int2(-2, 0), int2(0, 2), int2(0, -2), int2(1, 1), int2(-1, 1), int2(1, -1), int2(-1, -1) };
        const int2 qb = texelB(pr - (1.0 - t) * v.xy), qa = texelA((pr + t * v.xy) * (sc / scA));
        const float2 had = v.xy;
        float best = first * TRY_SHARE;
        bool moved = false;
        for (int k = 0; k < 10; ++k)
        {
            float4 n;
            if (k == 0)
                n = float4(mB(qb), rzB(qb), 1.0);
            else if (k == 1)
                n = float4(mA(qa), rzA(qa), 1.0);
            else
                n = motion_at(clamp(r + AROUND[k - 2], int2(0, 0), int2(rsz) - 1));
            // (One that does not lead to its own thing in B fits by chance alone.)
            if (n.w > 0.5 && length(n.xy - had) * sc.x > 0.5 && goesB(pr, n.xy))
            {
                const float d = differ(c, n.xy, sc);
                if (d < best)
                {
                    bool there = true;
                    [branch] if ((flags & F_TRIED) != 0u)
                        there = thereA(pr, n);
                    if (there)
                    {
                        best = d;
                        v.xyz = n.xyz;
                        moved = true;
                    }
                }
            }
        }
        if (moved)
        {
            cA = bilinear(frameA, c + t * v.xy * sc);
            cB = bilinear(frameB, c - (1.0 - t) * v.xy * sc);
        }
    }
    float2 m = v.xy * sc;
    float2 qA = c + t * m;
    float2 qB = c - (1.0 - t) * m;
    bool inA = inside(qA), inB = inside(qB);
    float zP = meters(v.z);
    bool visA = inA && !onA;
    float softA = 1.0;
    float2 mA_land = float2(1e4, 1e4);
    const bool visB0 = !hole && !ofA && inB && !onB;
    if (visA)
    {
        const int2 ra = texelA(qA / scA);
        mA_land = mA(ra);
        const float zA = meters(rzA(ra));
        const float far_k = (flags & F_NOCORE) == 0u ? length(m) / 150.0 : 0.0;
        visA = zA > zP * 0.97 - 0.05 && zA < zP * (1.3 + far_k) + 1.0;
        if (visA && visB0)
        {
            const float lim_m = max(4.0, 0.6 * length(v.xy));
            softA = 1.0 - saturate((length(mA_land - v.xy) - lim_m) / (0.5 * lim_m));
        }
    }
    bool visB = visB0;
    // (F_ARM: a texel is laid down up to one beside its place. Where A has the background there, that is what is here: B's if
    // it has it, else A's.)
    [branch] if (ofA && !visA && inA && all(isfinite(mA_land)))
    {
        zP = meters(rzA(texelA(qA / scA)));
        m = mA_land * sc;
        qA = c + t * m;
        qB = c - (1.0 - t) * m;
        inA = inside(qA);
        inB = inside(qB);
        const float zB = meters(rzB(texelB(qB / sc)));
        visB = inB && goesB(pr, mA_land) && zB > zP * 0.7 - 0.05;
        visA = inA && !visB;
        cA = bilinear(frameA, qA);
        cB = bilinear(frameB, qB);
    }
    const float dw = largest(abs(cA.rgb - cB.rgb));
    if (visA && visB && (flags & F_NOFRINGE) == 0u)
    {
        bool eA = near_edge(true, texelA(qA / scA), zP);
        bool eB = near_edge(false, texelB(qB / sc), zP);
        // (F_SMEAR: the texels beside a near thing carry its motion, so what goes with the background is two texels from it
        // at the least, and near_edge sees the thing by rounding only: dark dashes where the background begins.)
        [branch] if ((flags & F_SMEAR) != 0u && !eA && !eB && dw > 6.0)
        {
            eA = smeared(true, texelA(qA / scA), zP);
            eB = smeared(false, texelB(qB / sc), zP);
        }
        if (eA && !eB)
            visA = false;
        else if (eB && !eA)
            visB = false;
    }
    const float few = (flags & F_NOCORE) == 0u ? 200.0 : 48.0;
    const float fA = saturate(min(min(qA.x, lim.x - qA.x), min(qA.y, lim.y - qA.y)) / few);
    const float fB = saturate(min(min(qB.x, lim.x - qB.x), min(qB.y, lim.y - qB.y)) / few);
    // The car's glow lies on the road around it, and its own light. The road beside it in A is under the car a little later: A counted in full up to
    // the car's outline there and then not at all, and that outline stood on the road beside the car. It fades out towards it (and B the same).
    float nearA = 1.0, nearB = 1.0;
    [branch] if (light && visA && visB && length(m) > 24.0 && (flags & (F_NOCORE | F_NOBOTH)) == 0u)
    {
        nearA = clear_of(true, qA, m, zP, sc);
        nearB = clear_of(false, qB, m, zP, sc);
    }
    const float shA = visA ? (1.0 - t) * softA * max(light ? min(fA, nearA) : fA, 0.02) : 0.0;
    const float shB = visB ? t * max(light ? min(fB, nearB) : fB, 0.02) : 0.0;
    float wA = 1.0 - t;
    if (shA + shB > 0.0)
        wA = shA / (shA + shB);
    else if (inA != inB)
        wA = inA ? 1.0 : 0.0;
    else if (onA || onB)
        wA = onB ? 1.0 : 0.0;
    // Two reads of one plain place do not differ, nor does a sharper one; and of a sample that hardly counts the plain
    // read does.
    if (dw >= 1.0)
    {
        if (wA > SHARP_FROM)
            cA = cubic(frameA, qA, cA);
        if (1.0 - wA > SHARP_FROM)
            cB = cubic(frameB, qB, cB);
    }
    float4 o = cA * wA + cB * (1.0 - wA);
    // Dark places are alike by chance at night. Where the place itself is outside of all that lies between the two samples,
    // that it did not change says nothing: the unmoved picture stood as black spots in the glow of lamps.
    const float3 under = min(cA.rgb, cB.rgb) - still.rgb, over = still.rgb - max(cA.rgb, cB.rgb);
    const bool between = !light || max(largest(under), largest(over)) < max(4.0, 0.25 * dw);
    // As above: shading that stays in place on screen while the ground under it moves.
    if ((flags & F_NOSHADE) == 0u && !onA && !onB)
    {
        bool want = false;
        float differs = 1.0, edge = 0.0, taken = 0.0;
        // (F_DARK: a car's shadow on a road by night is a step of under ten. Measured against how bright the place is.)
        const float dim = (flags & F_DARK) != 0u ? clamp(largest(max(max(cA.rgb, cB.rgb), max(a0.rgb, b0.rgb))) / 64.0, 0.25, 1.0) : 1.0;
        // (F_BAND: as above.)
        const bool faded = (band && (wA >= 0.95 || (fA < 1.0 && softA >= 1.0))) || (light && min(fA, fB) < 1.0);
        if (visA && visB && ((wA > 0.05 && wA < 0.95) || faded) && (flags & (F_NOCORE | F_NOBOTH)) == 0u)
        {
            differs = saturate((dw - 10.0 * dim) / (10.0 * dim));
            // How far the frame's edge has moved the shares from what this time gives each: 0 none, 1 one frame alone.
            // (F_BAND: A alone is t away from its share, B alone 1 - t. By the larger of the two the first of two or three
            // pictures came to a half only, and stepped to 1 at the line.)
            const float whole = band ? (wA > 1.0 - t ? t : 1.0 - t) : max(t, 1.0 - t);
            if (min(fA, fB) < 1.0)
                edge = saturate((abs(wA - (1.0 - t)) / whole - 0.1) / 0.8);
            if (!between)
                differs = 0.0;
            want = max(differs, edge) > 0.0;
        }
        else if (wA <= 0.05 && !hole && inA && inB)
            want = length(mA_land) * sc.x < 16.0;
        else if (wA >= 0.95 && hole && inA)
        {
            want = !inB;
            if (inB)
            {
                const float2 mBq = mB(texelB(qB / sc));
                want = length(mBq - v.xy) < 0.35 * length(v.xy) + 2.0;
                if (!want && (flags & F_NOCORE) == 0u)
                {
                    const float2 u = c - (1.0 - t) * mBq * sc;
                    want = !(all(u >= float2(0.0, 0.0)) && all(u < lim));
                }
            }
        }
        if (want)
        {
            const float stays = largest(abs(lp5(frameA, float2(p)) - lp5(frameB, float2(p))));
            // Only where the place stays and what the motion brings there does not: beside leaves and edges two means
            // are alike by chance, and the unmoved picture stood among the moved one.
            if (inA && inB && stays < 12.0)
                differs *= saturate((largest(abs(lp5(frameA, qA) - lp5(frameB, qB))) - 2.0 * stays - 4.0 * dim) / (6.0 * dim));
            taken = max(differs, edge) * (1.0 - saturate((stays - 6.0) / 6.0));
            o.rgb = lerp(o.rgb, still.rgb, taken);
        }
        // A light that came or went between A and B (a flash of the exhaust, a lamp gone by) is drawn by the shares of A and B. Where one of them
        // is alone it was that one's light, all of it or none, in the car's outline: it gets the share of this time too.
        [branch] if (light && length(m) > 8.0 && (shA + shB) > 0.0 && taken < 1.0 && abs(wA - (1.0 - t)) > 0.1 && (flags & (F_NOCORE | F_NOBOTH)) == 0u)
        {
            const float3 come = (wA > 0.05 ? lit(qA, sc, scA) * wA : 0.0) + (wA < 0.95 ? lit(qB, sc, scA) * (1.0 - wA) : 0.0);
            o.rgb = clamp(o.rgb + come * ((1.0 - taken) * (wA - (1.0 - t)) * saturate((largest(abs(come)) - 2.0) / 3.0)), 0.0, 255.0);
        }
        // And one sample alone, because the car hides the other, can be of another light: road in the car's shadow, and a second shadow beside it.
        // Again where each sample's own place is as bright in A as in B: then this place is no brighter and no darker than A and B show it, however
        // much these two differ (at speed on a bright road more than the rules above allow).
        [branch] if (light && length(m) > 8.0 && (shA + shB) > 0.0 && taken < 1.0 && (flags & (F_NOCORE | F_NOBOTH)) == 0u)
        {
            const float3 a = lp5(frameA, float2(p)), b = lp5(frameB, float2(p)), aa = lp5(frameA, qA), bb = lp5(frameB, qB);
            const float3 here = b - a, atA = lp5(frameB, qA) - aa, atB = bb - lp5(frameA, qB);
            // (a light that changed the same way here is no thing that moved)
            const float moves = max(wA > 0.05 ? min(largest(abs(atA)), largest(abs(atA - here))) : 0.0, wA < 0.95 ? min(largest(abs(atB)), largest(abs(atB - here))) : 0.0);
            const float3 used = aa * wA + bb * (1.0 - wA);
            const float own = du < 40.0 ? 0.35 : 1.0; // (a line or an edge that went over the place is no light)
            const float3 near_lo = lerp(still.rgb, min(a0.rgb, b0.rgb), own) - 1.0, near_hi = lerp(still.rgb, max(a0.rgb, b0.rgb), own) + 1.0;
            const float3 held = clamp(o.rgb, near_lo, near_hi);
            // (Right beside the car a mean has the car in it, and the pixel itself tells.)
            float far = largest(abs(clamp(used, min(a, b), max(a, b)) - used));
            if (wA <= 0.05 && length(mA_land) * sc.x < 16.0)
                far = max(far, largest(abs(held - o.rgb)));
            o.rgb = lerp(o.rgb, held, saturate((far - moves) / 3.0) * (1.0 - saturate((moves - max(12.0, 0.65 * far)) / max(12.0, 0.3 * far))));
        }
        // Where neither counts for much, A right beside the car and B at the edge of the frame, both can be darker than the place ever was. As past the
        // line where B ends (below): the unmoved picture. (Not along the frame's edges where no such thing is near.)
        if (light && visA && visB)
            o = lerp(o, still, (1.0 - min(nearA, nearB)) * (1.0 - saturate(max(min(fA, nearA), min(fB, nearB)) / 0.35)));
    }
    if (offB && inA && length(mA_land) * sc.x < 24.0 && length(mA_land - v.xy) > 0.6 * length(v.xy))
        o = still;
    // A thin near thing (a pole, a wire) passing between its places in A and B, both of which show what is behind it
    // here: not the place itself, at any distance.
    const float z0 = min(meters(rzA(texelA(c / scA))), meters(rzB(texelB(pr))));
    const bool thin = visA && (visB || ofA) && z0 > 1.5 && zP < z0 * 0.85;
    if (!thin && between)
    {
        // Plain and the same in both: the inside of a panel, if the motion brings two different things here.
        bool panel = false;
        if (du < 2.5 && dw > 10.0 && length(m) > 2.0)
        {
            int ns = 0;
            for (int k = 0; k < 4; ++k)
            {
                const int2 n = p + (k == 0 ? int2(2, 0) : k == 1 ? int2(-2, 0) : k == 2 ? int2(0, 2) : int2(0, -2));
                ns += largest(abs(fetch(frameA, n).rgb - fetch(frameB, n).rgb)) < 2.5 ? 1 : 0;
            }
            panel = ns >= 3;
        }
        // (F_CHANCE: on a grainy lit road, in hair and in stripes one pixel in many is alike by chance.)
        bool overlay = visA && visB && du < 0.25 * dw && du < 24.0 && dw > 48.0;
        [branch] if (overlay && (flags & F_CHANCE) != 0u)
            overlay = stays_around(p, min(0.25 * dw, 24.0));
        if (panel || overlay)
            o = still;
    }
    outImg[p] = shown(o, p, b0);
}
#endif // MVFG_FINE
#endif
