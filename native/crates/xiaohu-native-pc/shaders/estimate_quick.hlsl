// The light around gathered at the same points from the same cells as in estimate.hlsl, in less time (src/render/estimate_quick.rs, `ESTIMATE_QUICK`). By
// Xiaohu's contributors, GPL-3.0-or-later; what it works out is that of estimate.hlsl, which is taken in whole: its own programs are made as before.
//
//   dxc -HV 2018 -T cs_6_6 -E <entry> -Fo estimate_<entry>.dxil estimate_quick.hlsl      for place_quick, gather_quick, gather_quick_half and gather_quick_more
//
// A point takes the light of all 2,304 cells, one after the other, in one thread, and reads 32 bytes for each of them out of a buffer that may be written. So
// the card waits twice: every step for those reads, and at the end, with much of it empty, for threads that cannot be any shorter. Here
//   * a point's cells are shared out among SLICES threads, and what those found is added up;
//   * the cells are read as constants, which a card of NVIDIA's has once for all 32 threads that go in step.
// The sums are of the same numbers in another order, so the last bits of the light may differ, and nothing else.
#include "estimate.hlsl"

#define RS_QUICK RS ", CBV(b1, flags=DATA_VOLATILE), CBV(b2, flags=DATA_VOLATILE)"
// The same memory as `cells`: the light they send out, and from CELLS on the slow mean and where they are.
cbuffer Lights : register(b1) { float4 lights[CELLS]; };
cbuffer Places : register(b2) { float4 mean_and_places[CELLS + 1]; };

#define WAVE 32
#define SLICES 4
#define OF_SLICE (CELLS / SLICES)
// Of each thread: red, green and blue, each with the directions it comes from, and the directions of all that there is, with how much that is.
groupshared float4 found_red[WAVE * SLICES];
groupshared float4 found_green[WAVE * SLICES];
groupshared float4 found_blue[WAVE * SLICES];
groupshared float4 found_all[WAVE * SLICES];

// What `light_at` adds up for a place, of the cells from `first` on.
void add_up(float3 p, uint first, inout float4 red, inout float4 green, inout float4 blue, inout float4 whole) {
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    for (uint i = 0; i < OF_SLICE; i++) {
        float4 c = mean_and_places[first + i + 1];
        float3 L = lights[first + i].rgb;
        float3 d = c.xyz - p;
        float dd = dot(d, d);
        float w = c.w / (dd + r2);
        float4 dir = w * float4(d / sqrt(dd + 0.25 * r2), 1.0);
        whole += dir;
        red += L.r * dir;
        green += L.g * dir;
        blue += L.b * dir;
    }
}

// One slice of a place's light, by the thread `part` (across: which place of the group, down: which slice).
void slice_of(float3 p, uint2 part, bool wanted) {
    float4 red = 0, green = 0, blue = 0, whole = 0;
    if (wanted) {
        // (Where threads go in step by 64, two slices do so together, and then each thread has cells of its own.)
        if (WaveActiveAllEqual(part.y)) add_up(p, WaveReadLaneFirst(part.y) * OF_SLICE, red, green, blue, whole);
        else add_up(p, part.y * OF_SLICE, red, green, blue, whole);
    }
    uint one = part.y * WAVE + part.x;
    found_red[one] = red;
    found_green[one] = green;
    found_blue[one] = blue;
    found_all[one] = whole;
}

// Behind a barrier: the slices together, put where `light_at` puts them.
void put_together(uint across, uint at0) {
    float4 red = 0, green = 0, blue = 0, whole = 0;
    for (uint i = 0; i < SLICES; i++) {
        red += found_red[i * WAVE + across];
        green += found_green[i * WAVE + across];
        blue += found_blue[i * WAVE + across];
        whole += found_all[i * WAVE + across];
    }
    float much = max(whole.w, 1e-6);
    float3 lit = float3(red.w, green.w, blue.w) / much;
    float3 toward = whole.xyz / much;
    put(at0, float4(red.xyz / much - lit.r * toward, lit.r));
    put(at0 + 1, float4(green.xyz / much - lit.g * toward, lit.g));
    put(at0 + 2, float4(blue.xyz / much - lit.b * toward, lit.b));
}

// `gather_at` for the 32 points of a group, one to each thread across. (No way out in front of the barrier.)
void gather_slices(uint2 at, uint2 part) {
    bool ready = mean_and_places[0].a != 0.0;
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at) + 0.5) * size / float2(PX, PY)), size);
    slice_of(p, part, ready);
    GroupMemoryBarrierWithGroupSync();
    if (!ready || part.y != 0) return;
    uint point_at = at.y * PX + at.x;
    put_together(part.x, point_at * 3);
    others_at(at, p, size, point_at);
}

[RootSignature(RS_QUICK)]
[numthreads(WAVE, SLICES, 1)]
void gather_quick(uint3 group : SV_GroupID, uint3 part : SV_GroupThreadID) {
    gather_slices(uint2(group.x * WAVE + part.x, group.y), part.xy);
}

// As `gather_half`.
[RootSignature(RS_QUICK)]
[numthreads(WAVE, SLICES, 1)]
void gather_quick_half(uint3 group : SV_GroupID, uint3 part : SV_GroupThreadID) {
    uint x = group.x * WAVE + part.x;
    gather_slices(uint2(x, group.y * 2 + ((x + ((count & OTHER_HALF) != 0 ? 1 : 0)) & 1)), part.xy);
}

// As `gather_more`: no point lists more than three surfaces, so three groups deep there is a thread for each.
[RootSignature(RS_QUICK)]
[numthreads(WAVE, SLICES, 1)]
void gather_quick_more(uint3 group : SV_GroupID, uint3 part : SV_GroupThreadID) {
    uint i = group.z * PX * PY + group.x * WAVE + part.x;
    bool listed = i < raw_points.Load(MORE * 16);
    uint4 one = 0;
    if (listed) one = raw_points.Load4((MORE + 1 + i) * 16);
    slice_of(asfloat(one.xyz), part.xy, listed);
    GroupMemoryBarrierWithGroupSync();
    if (listed && part.y == 0) put_together(part.x, one.w);
}

// As `place`, which has 75 steps one after the other for 72 groups, next to nothing for a card to do at once: five threads for a cell, 15 steps each.
[RootSignature(RS_QUICK)]
[numthreads(8, 4, 5)]
void place_quick(uint3 at : SV_DispatchThreadID) {
    if (all(at == 0)) points[MORE] = 0;
    float2 size = float2(width, height);
    uint cell = at.y * CX + at.x;
    for (uint k = 0; k < 15; k++) {
        uint i = at.z * 15 + k;
        uint2 first = uint2(i / 3 % 5 * 3, i / 15 * 3 + i % 3);
        float3 d;
        for (uint j = 0; j < 3; j++) {
            float2 in_cell = (float2(first.x + j, first.y) + 0.5) / 15.0;
            int2 q = int2((float2(at.xy) + in_cell) * size / float2(CX, CY));
            d[j] = depth.Load(int3(clamp(q, int2(0, 0), int2(size) - 1), 0));
        }
        cells[DEPTHS + cell * 75 + i] = float4(max(max(d, 1e-7) / near, 0.001), 0.0);
    }
}
