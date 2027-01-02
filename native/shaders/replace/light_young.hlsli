#ifndef XIAOHU_NATIVE_LIGHT_YOUNG_INCLUDED
#define XIAOHU_NATIVE_LIGHT_YOUNG_INCLUDED

// For 34fb51b8a0312e82 with XIAOHU_NATIVE_YOUNG_LIGHT alone (the part `young_light`, `render/young_light.rs`); behind `light_nearby.hlsli`. No pack has it.
//
// Ground that a car has just left has no light of earlier frames, and begins with this frame's few rays. `light_round` evens out the first frame, but in the
// second the light is half this frame's raw one again, in the third a third: dark grain beside and under what drives, in the shade above all, which the
// upscaler makes larger. The same where the probes' light is unsteady, for there the title never keeps more than a frame or two. So a light that is young
// takes this frame's from round it as well, and less and less so as it gets older.
//
// That the grain lies in the first six frames, that a mean of this frame's light in the same plane takes it away, and that the first two frames want more
// points than the others was found and seen in the game by VictorGabb (`native/NOTICE.md`); the code here is ours.

/// So many frames a light is young.
static const int YOUNG = 6;

/// How much of the mean a light of so many frames takes: all of it up to the fourth, two thirds and one third in the last two.
float young_share(int frames) { return saturate((float)(YOUNG + 1 - frames) * 0.333333343f); }

/// Where the point `n` of the grid looks: three points apart where they are `spread`, else two. Its x and y make an even sum in any case, for with
/// `XIAOHU_NATIVE_GI_HALF_GATHER` the others have no light of this frame, but what lay in their memory.
int2 young_place(int2 n, bool spread)
{
    return spread ? int2(3 * n.x + ((n.x + n.y) & 1), 3 * n.y) : 2 * n;
}

/// This frame's light (pressed) of a point with that round it, by how young it is (`frames`, from 1 on). Only what is of its kind, in its plane and facing its
/// way counts: by depth alone a road that one looks along has nobody near. `aside`: as `light_round` has it. `ray`, `right`, `down`: the way to the point, and
/// what it is more by a point further. `wide`: 25 points in the first two frames (something stood before it), else 9.
float3 light_young(int2 pix, int2 aside, int2 last, bool someTilesOut, uint kind, float3 N, float3 pos, float z, float3 ray, float3 right, float3 down,
    float2 toDepth, float3 own, float exposure, int frames, bool wide)
{
    const float share = young_share(frames);
    if (share <= 0.0f)
    {
        return own;
    }
    const bool spread = wide && frames <= 2;
    const int reach = spread ? 2 : 1;
    const float invZ = 1.0f / max(9.99999975e-06f, z);
    float4 sum = float4(own, 1.0f);
    [loop]
    for (int y = -reach; y <= reach; ++y)
    {
        [loop]
        for (int x = -reach; x <= reach; ++x)
        {
            const int2 off = aside + young_place(int2(x, y), spread);
            const int2 at = pix + off;
            if (all(off == 0) || any(at < 0) || any(at > last))
            {
                continue;
            }
            const float depth = depthTex.Load(int3(at, 0)).x;
            const uint flags = gbufMatTex.Load(int3(at, 0)).y;
            const uint low = flags & 7u;
            const uint its = (low & 3u) == 1u ? 1u : low == 2u ? 2u : (low == 3u || (flags & 64u) != 0u) ? 3u : 0u;
            // (A tile the title leaves out is black, and says nothing.)
            if (depth == 0.0f || its != kind || (someTilesOut && tileMaskTex.Load(int3(at >> 4, 0)).x != 0u))
            {
                continue;
            }
            // A fiftieth of the depth out of the plane is too far, and so is a direction the title would not take either.
            const float3 there = (toDepth.x / ((toDepth.y + 1.0f) - depth)) * (ray + (float)off.x * right + (float)off.y * down);
            const uint3 n8 = uint3(255.0f * gbufNormTex.Load(int3(at, 0)).xyz);
            const uint n24 = n8.x | (n8.y << 8u) | (n8.z << 16u);
            const float alike = dot(N, decode_oct(mad(0.000488400517f, float2(n24 & 4095u, (n24 >> 12u) & 4095u), -1.0f)));
            const float w = (1.0f - saturate(50.0f * invZ * abs(dot(N, there - pos)))) * saturate(8.0f * (alike - 0.75f));
            if (w > 0.0f)
            {
                sum += w * float4(light_pressed(max(curDiffTex.Load(int3(at, 0)).xyz * exposure, 0.0f)), 1.0f);
            }
        }
    }
    return lerp(own, sum.xyz / sum.w, share);
}

#endif
