// `raise_shared` without redundant depth reads and with sky quads (`depth == 0`) skipped (`ESTIMATE_RAISE_FAST`). By Xiaohu's contributors,
// GPL-3.0-or-later; estimate.hlsl is included unchanged so `raise` and `raise_shared` compile bit-identically as before.
//
//   dxc -HV 2018 -T cs_6_6 -E raise_shared_fast -Fo estimate_raise_shared_fast.dxil estimate_raise_fast.hlsl
//
// Compared to `raise_shared`:
//   * Loads the 16x16 tile plus a 1-pixel halo (18x18 = 324 floats, 1,296 B) once into groupshared `tile_d`, eliminating all 5x/pixel `facing()`
//     and quad-classification `depth.Load` duplicates (~324 coalesced loads vs ~1,856 loads/tile).
//   * Skips sky pixels (`depth == 0.0`, which `34fb51b8a0312e82` has already cleared to 0 and no lighting pass reads): pure-sky quads add 0 entries
//     to `place_at` (saving the 4x4 `points` gather) and sky threads return before `facing()` / `light[p]`.
//   * Every non-sky pixel computes the exact same float operations and writes the bit-identical packed uint as `raise_shared`.
#include "estimate.hlsl"

#define HALO (WIDE + 2)
groupshared float tile_d[HALO * HALO];

float3 seen_tile(int2 local, int2 corner, float2 size) {
    float d = tile_d[(local.y + 1) * HALO + (local.x + 1)];
    float z = min(near / max(d, 1e-7), 1000.0);
    int2 p = corner + local;
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}

float3 facing_tile(int2 local, int2 corner, float2 size, float3 c) {
    float3 l = seen_tile(local + int2(-1, 0), corner, size);
    float3 r = seen_tile(local + int2(1, 0), corner, size);
    float3 u = seen_tile(local + int2(0, -1), corner, size);
    float3 d = seen_tile(local + int2(0, 1), corner, size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    return dot(n, c) > 0.0 ? -n : n;
}

[RootSignature(RS)]
[numthreads(WIDE, WIDE, 1)]
void raise_shared_fast(uint3 group : SV_GroupID, uint3 at : SV_DispatchThreadID, uint3 part : SV_GroupThreadID, uint one : SV_GroupIndex) {
    float2 size = float2(width, height);
    int2 corner = int2(group.xy) * WIDE;
    bool ready = cells[CELLS].a != 0.0 && points[POINTS_READY].x != 0.0;
    float creases = other > 0.0 ? 0.0 : strength;
    if (one == 0) places = 0;
    // Load 18x18 depths (tile + 1-pixel halo) once for the whole group (324 loads across 256 threads).
    for (uint idx = one; idx < HALO * HALO; idx += WIDE * WIDE) {
        int2 local = int2(idx % HALO, idx / HALO) - 1;
        int2 p = clamp(corner + local, int2(0, 0), int2(size) - 1);
        tile_d[idx] = depth.Load(int3(p, 0));
    }
    GroupMemoryBarrierWithGroupSync();
    if (one < QUADS * QUADS) {
        uint2 q = uint2(one % QUADS, one / QUADS) * 2;
        float qd[4];
        float most = 0.0, least = 1e9;
        [unroll] for (uint i = 0; i < 4; i++) {
            float d = tile_d[(q.y + (i >> 1) + 1) * HALO + (q.x + (i & 1) + 1)];
            qd[i] = d;
            most = max(most, d);
            least = min(least, d);
        }
        // Pure-sky quad (all four depths == 0): omit completely from `place_at`.
        if (most > 0.0) {
            bool same = most - least <= ONE_DEPTH * most;
            as_one[one] = same;
            if (same) {
                uint first;
                InterlockedAdd(places, 1, first);
                place_at[first] = q.y * WIDE + q.x;
            } else {
                uint count = uint(qd[0] > 0.0) + uint(qd[1] > 0.0) + uint(qd[2] > 0.0) + uint(qd[3] > 0.0);
                uint first;
                InterlockedAdd(places, count, first);
                uint out_i = first;
                [unroll] for (uint k = 0; k < 4; k++) {
                    if (qd[k] > 0.0) {
                        place_at[out_i++] = (q.y + (k >> 1)) * WIDE + q.x + (k & 1);
                    }
                }
            }
        } else {
            as_one[one] = true;
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (one < places) {
        uint to = place_at[one];
        int2 local = int2(to % WIDE, to / WIDE);
        int2 p = corner + local;
        float3 c = seen_tile(local, corner, size);
        float noise = frac(52.9829189 * frac(dot(float2(p), float2(0.06711056, 0.00583715))));
        float open = 1.0;
        float px = min(radius * size.y / (2.0 * tan_y * c.z), 128.0);
        if (creases > 0.0 && px >= 1.5 && c.z < 400.0) {
            float3 n = facing_tile(local, corner, size, c);
            float hidden = 0.0;
            const int N = 12;
            for (int i = 0; i < N; i++) {
                float a = i * 2.399963 + noise * 6.2831853;
                float2 o = float2(cos(a), sin(a)) * (sqrt((i + 0.5) / N) * px);
                float3 v = seen(p + int2(round(o)), size) - c;
                float vv = dot(v, v);
                float over = dot(v, n) - 0.004 * c.z - 0.005;
                hidden += max(over, 0.0) / sqrt(vv + 1e-6) * saturate(1.0 - vv / (radius * radius));
            }
            open = saturate(1.0 - creases * 2.0 * hidden / N);
        }
        float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5 + (noise - 0.5) * 0.5;
        int2 g0 = int2(floor(g));
        float2 f = g - float2(g0);
        float4 sr = 0, sg = 0, sb = 0;
        float sum = 0;
        for (int k = 0; k < 4; k++) {
            int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
            float4 zs = points[OTHER_Z + q.y * PX + q.x];
            float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
            for (uint j = 0; j < 4; j++) {
                if (j > 0 && zs[j] <= 0.0) continue;
                float w = (b.x * b.y + 1e-3) * at_depth(zs[j], c.z);
                uint from = (q.y * PX + q.x) * 3 + (j > 0 ? OTHERS + (j - 1) * PX * PY * 3 : 0);
                sr += w * points[from];
                sg += w * points[from + 1];
                sb += w * points[from + 2];
                sum += w;
            }
        }
        around_r[to] = sr / sum;
        around_g[to] = sg / sum;
        around_b[to] = sb / sum;
        opens[to] = open;
    }
    GroupMemoryBarrierWithGroupSync();
    if (!ready || at.x >= width || at.y >= height) return;
    if (tile_d[(part.y + 1) * HALO + (part.x + 1)] == 0.0) return;
    int2 local = int2(part.xy);
    int2 p = int2(at.xy);
    float3 n = facing_tile(local, corner, size, seen_tile(local, corner, size));
    uint2 mine = as_one[part.y / 2 * QUADS + part.x / 2] ? part.xy / 2 * 2 : part.xy;
    uint of = mine.y * WIDE + mine.x;
    float4 sr = around_r[of], sg = around_g[of], sb = around_b[of];
    float3 all = float3(sr.w, sg.w, sb.w);
    float3 found = clamp(all + 1.2 * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)), 0.2 * all, 2.5 * all);
    found = (lerp(found, cells[CELLS].rgb, other > 0.0 ? 0.2 : MEAN_SHARE) + evenly()) * level * opens[of];
    light[p] = pack((isnan(found) || isinf(found)) ? 0.0 : max(found, 0.0));
}
