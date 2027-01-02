// What paint that is not smooth, skin and cloth reflect without rays, in a room (src/render/estimate.rs, `Role::Gathers`). By Xiaohu's contributors,
// GPL-3.0-or-later; the cells and points are those of estimate.hlsl, which is taken in whole: its own programs are made as before.
//
//   dxc -HV 2018 -T cs_6_6 -E <entry> -Fo estimate_<entry>.dxil estimate_shine.hlsl      for tell_rooms, hold_shine, tell_picture and hold_shine_once
//
// The engine sends no ray of reflections for such things. Its final gather gives them the light of the nearest probe from where the ray would go
// (`CS_FinalGather_*`, the pictures at 12 and 13 of its table 1). Without rays a probe has the sky's light wherever the screen shows nothing, if the engine takes
// its place for one outdoors. In a room it does not: there the probes' light is nought, but at some places all the same, doors in their frames above all. Those
// reflected a sky 180 times as bright as the room and glowed blue and white, in grains where the paint is now smoother and now less so. `raise` does not help:
// it writes over the light itself, not over what is reflected of it.
#include "estimate.hlsl"

// Behind the last place of estimate_open.hlsl, one a point: the brightest light the probes have for what the point's tile shows, and whether that is a surface.
#define PROBES_AT (MORE + 1 + 3 * PX * PY + CELLS + 1)

float bright(float3 c) { return dot(max(c, 0.0), LUMA); }
float3 unpack(uint v) { return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0); }

// One thread a point. `light` is the light of the probes as the gather has written it just now, before anything of the frames before is blended into it.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void tell_rooms(uint3 at : SV_DispatchThreadID) {
    if (at.x >= PX || at.y >= PY) return;
    float2 size = float2(width, height);
    float most = 0.0, surface = 0.0;
    for (uint i = 0; i < 4; i++) {
        int2 p = int2((float2(at.xy) + 0.25 + 0.5 * float2(i & 1, i >> 1)) * size / float2(PX, PY));
        if (seen(p, size).z >= 999.0) continue;
        surface = 1.0;
        most = max(most, bright(unpack(light[p])));
    }
    points[PROBES_AT + at.y * PX + at.x] = float4(most, surface, 0.0, 0.0);
}

groupshared float3 part_of[64];
// How bright the picture is, and the share of its surfaces that have nothing from the probes: all of a room but such places, next to none outdoors.
groupshared float2 picture;

// That, by the 64 threads of a group together.
void look_at_picture(uint one) {
    // 64 places of the picture. (By the fourth root: what glows itself, a window or a lamp counts for little.)
    uint2 spot = uint2(one % 8, one / 8);
    float4 there = points[PROBES_AT + (spot.y * 11 + 6) * PX + spot.x * 20 + 10];
    float lit = bright(cells[(spot.y * 9 / 2 + 2) * CX + spot.x * 8 + 4].rgb);
    part_of[one] = float3(sqrt(sqrt(lit)), there.y, there.y > 0.0 && there.x <= 1e-6 ? 1.0 : 0.0);
    GroupMemoryBarrierWithGroupSync();
    if (one == 0) {
        float3 sum = 0.0;
        for (uint i = 0; i < 64; i++) sum += part_of[i];
        float whole = sum.x / 64.0;
        whole *= whole;
        picture = float2(whole * whole, sum.y > 0.0 ? sum.z / sum.y : 0.0);
    }
}

#ifdef GRAINS
// (estimate_grains.hlsl, which says why.) How sure it is that a texel `has` its light by chance, while most of what is beside it has none. Two ways to tell:
// next to nobody beside it is half as bright; or what it and those beside it have on average is the share of it that a wide light such as the sky would give.
// (All eight are of the texel's own half of a chequered picture: with `XIAOHU_NATIVE_GI_HALF_GATHER_RAYLESS` the other half holds nothing of this frame.)
static const int2 BESIDE[8] = { int2(1, 1), int2(-1, 1), int2(1, -1), int2(-1, -1), int2(2, 0), int2(-2, 0), int2(0, 2), int2(0, -2) };
float alone(int2 at, int2 size, float has, float probes) {
    float alike = 0.0, sum = has;
    for (uint i = 0; i < 8; i++) {
        // (Some of them may be held already in this very pass. They were as alone as this one, so they count as dark rightly.)
        float beside = min(bright(reflected[clamp(at + BESIDE[i], int2(0, 0), size - 1)]), 1000.0);
        alike += beside >= 0.5 * has ? 1.0 : 0.0;
        sum += min(beside, has);
    }
    // (At the corner of a lamp's reflection three of the eight are as bright, along its edge five: those stay, and so none of it is eaten away from the edge.)
    float single = 1.0 - smoothstep(0.125, 0.375, alike / 8.0);
    float sown = smoothstep(0.15, 0.3, probes / max(sum / 9.0, 0.5 * has));
    return max(single, sown);
}
#endif

// `reflected`: what is reflected of the probes' light. Under the open sky it stays as it is. `picture`: as above.
void hold(uint2 at, float2 picture) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    if (cells[CELLS].a == 0.0 || points[POINTS_READY].x == 0.0) return;
    float3 was = reflected[at];
    was = any(isnan(was)) || any(isinf(was)) ? 0.0 : max(was, 0.0);
    float has = dot(was, LUMA);
#ifdef GRAINS
    // (estimate_grains.hlsl: in a room the sky by night counts too, which is darker than that and still many times as bright as an unlit house.)
    if (has <= lerp(0.02, 1e-5, smoothstep(0.3, 0.6, picture.y))) return;
#else
    // Nothing was put there, as on most of the picture, or it is darker than the sky by day: that does not glow.
    if (has <= 0.02) return;
#endif
    float2 size = float2(width, height);
    float z = seen(int2(at), size).z;
    // Of the four points around: the brightest light the probes have, and the light around at the surface that is nearest to this one's depth.
    int2 g0 = int2(floor((float2(at) + 0.5) / size * float2(PX, PY) - 0.5));
    float probes = 0.0, least = 1e9;
    uint from = 0;
    for (uint k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        uint of = uint(q.y * PX + q.x);
        probes = max(probes, points[PROBES_AT + of].x);
        float4 zs = points[OTHER_Z + of];
        for (uint j = 0; j < 4; j++) {
            float off = abs(zs[j] - z);
            if (zs[j] <= 0.0 || off >= least) continue;
            least = off;
            from = of * 3 + (j > 0 ? OTHERS + (j - 1) * PX * PY * 3 : 0);
        }
    }
    float3 around = float3(points[from].w, points[from + 1].w, points[from + 2].w);
    around = any(isnan(around)) || any(isinf(around)) ? 0.0 : max(around, 0.0);
    around = lerp(around, max(cells[CELLS].rgb, 0.0), 0.2) + evenly();
    // The sky is wide: the surface's own light has a good part of what it reflects (0.38 on a door). A lamp or a patch of sun that the screen shows is narrow
    // (0.1), and stays.
    float wide = smoothstep(0.1, 0.25, probes / has);
    // In a room from twice the light around on. Where the engine says nothing of a room, only where no sky could leave all there is so dark: outdoors by day
    // what is reflected is up to 20 times as bright as the picture, and 50 in the darkest corners.
    float room = smoothstep(0.3, 0.6, picture.y);
#ifdef INSIDE_AT
    // (estimate_inside.hlsl: the picture shows a room, whatever the engine takes it for. What is far is seen through its door or window.)
    float inside = smoothstep(0.3, 0.7, points[INSIDE_AT].x) * (1.0 - smoothstep(25.0, 50.0, z));
    room = max(room, inside);
#endif
    // (There by what is around the surface itself: the street in a window keeps its sky.)
    float many = has / max(lerp(min(bright(around), picture.x), bright(around), room), 1e-4);
    float held = wide * smoothstep(lerp(30.0, 2.0, room), lerp(80.0, 6.0, room), many);
#ifdef INSIDE_AT
    // No sky at all in there, not a part of it either: from 1.5 times the light around on, and by less light of the probes, for a wall may have the sky from few sides.
    held = max(held, inside * smoothstep(0.05, 0.15, probes / has) * smoothstep(1.5, 3.0, many));
#endif
#ifdef GRAINS
    if (room > 0.0 && many > 2.0) held = max(held, room * alone(int2(at), int2(w, h), has, probes) * smoothstep(2.0, 6.0, many));
#endif
    if (held > 0.0) reflected[at] = lerp(was, around, held);
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void hold_shine(uint3 at : SV_DispatchThreadID, uint one : SV_GroupIndex) {
    look_at_picture(one);
    GroupMemoryBarrierWithGroupSync();
    hold(at.xy, picture);
}

// The same in two programs, as what is asked of the picture is the same for all of it: `hold_shine` has each of its groups work it out, 51,000 times a frame at
// 1704x960, and next to nobody goes on behind it. One group of this, behind `tell_rooms`, which leaves the place free (the end of its first point).
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void tell_picture(uint one : SV_GroupIndex) {
    look_at_picture(one);
    if (one == 0) points[PROBES_AT].zw = picture;
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void hold_shine_once(uint3 at : SV_DispatchThreadID) {
    hold(at.xy, points[PROBES_AT].zw);
}
