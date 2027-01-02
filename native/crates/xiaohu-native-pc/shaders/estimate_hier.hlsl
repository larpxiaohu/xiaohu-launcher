// Two-level hierarchical light gather (`src/render/estimate_hier.rs`, `ESTIMATE_HIER`), built on estimate_quick.hlsl. By Xiaohu's contributors,
// GPL-3.0-or-later; estimate.hlsl and estimate_quick.hlsl are taken unchanged so all existing programs compile identically.
//
//   dxc -HV 2018 -T cs_6_6 -E <entry> -Fo estimate_<entry>.dxil estimate_hier.hlsl
//       for coarse, place_hier, gather_hier, gather_hier_half and gather_hier_more
//
// Instead of summing all 2,304 fine cells for every point, `coarse` merges each 4x4 block of fine cells into 16x9 = 144 coarse blocks behind `mean`.
// Mixed-depth blocks (from 2 * z_min on, wholly from 3 * z_min, e.g. foreground wall/lamp in front of sky) split softly into two depth strata (near and
// far) so a near surface never merges with the sky behind it; in a block of one depth the second stratum holds its bright cells.
// Each point sums all 144 coarse blocks (from groupshared, weighted by 1 - t) plus the 3x3 coarse
// blocks around it at fine resolution (weighted by t = smoothstep(1.5, 1.0, max(|bx - gx|, |by - gy|))). Because t and its derivative are 0 at the 3x3
// boundary, crossing from one coarse block to the next produces zero step on a flat wall.
//
// In `gather_hier_more` the 32 lanes of a warp hold scattered screen positions (written concurrently by atomics), so fine cells are read from `cells`
// (L1D) rather than the CBVs `lights`/`mean_and_places` (avoiding 32-way LDC serialization on NVIDIA), and empty groups return before the barriers.
#include "estimate_quick.hlsl"

#define CCX 16
#define CCY 9
#define COARSE (CCX * CCY)
// Behind WHOLE + 1 + CELLS (79 * CELLS + 2): two depth strata per coarse block (near, then far), each a light and a place (same kernel as fine cells).
#define COARSE_NEAR_L (WHOLE + 1 + CELLS)
#define COARSE_NEAR_P (COARSE_NEAR_L + COARSE)
#define COARSE_FAR_L  (COARSE_NEAR_P + COARSE)
#define COARSE_FAR_P  (COARSE_FAR_L + COARSE)
// How `coarse` sorts the 16 fine cells of a block into its two strata:
// 1. Soft depth split: `u = log2(z)` mean and standard deviation replace `sqrt(z_min * z_max)` and the binary `2.5x` snap.
//    `split_t = smoothstep(log2(2), log2(3), u_max - u_min)` fades the split in over 2x..3x, and each cell's far share ramps smoothly
//    across `u_mean +- clamp(0.25 * u_sd, 0.04, 0.35)`. For any >= 2x split (even 15-vs-1 sky/foreground) `0.25 * u_sd < u_maj - u_mean`,
//    so 0% sky leaks into `near`, while removing 1 foreground cell from a 3-layer (10 m / 120 m / 1000 m) block leaves the building in `near`.
// 2. Blinking lamp: pure area-weighted positions (`w` alone, never `w * luma`) so dark cells never move when a lamp blinks. When depth is
//    coherent (`z_max < 2x * z_min`), `bright_t = 1 - smoothstep(log2(1.5), log2(2), u_max - u_min)` uses the otherwise-empty `far` slot for
//    bright outlier cells (`1.5x..2.5x` block mean luma), keeping both the lamp and the dark wall at their own places and weights.
//    Because `bright_t` and `split_t` have disjoint support, `f in [0, 1]` is C1 everywhere and `w_n + w_f == sum w`, `L_n + L_f == sum w*L` exactly.
static const float COARSE_BRIGHT_LO = 0.5849625; // log2(1.5)
static const float COARSE_SPLIT_LO  = 1.0;       // log2(2.0)
static const float COARSE_SPLIT_HI  = 1.5849625; // log2(3.0)
static const float COARSE_LUMA_LO   = 1.5;
static const float COARSE_LUMA_HI   = 2.5;

// Shared coarse cache (9,216 B) + bank-conflict-free scratch for `others_at_lean` (4,736 B; unused and stripped in `gather_hier_more`).
// Together with `found_{red,green,blue,all}` (8,192 B): 22,144 B <= 32 KiB.
groupshared float4 c_near_l[COARSE];
groupshared float4 c_near_p[COARSE];
groupshared float4 c_far_l[COARSE];
groupshared float4 c_far_p[COARSE];
groupshared float tile_zs[WAVE * 37];

// One thread per 4x4 coarse block (`[2, 2, 1]` groups of `[8, 8, 1]`), run right behind `mean` in `Role::Keeps`.
[RootSignature(RS_QUICK)]
[numthreads(8, 8, 1)]
void coarse(uint3 at : SV_DispatchThreadID) {
    if (at.x >= CCX || at.y >= CCY) return;
    uint bx = at.x, by = at.y;
    uint b = by * CCX + bx;
    float u_min = 1e9, u_max = -1e9, u0 = 0.0, du_sum = 0.0, du2_sum = 0.0, luma_sum = 0.0, n = 0.0;
    for (uint dy = 0; dy < 4; dy++) {
        uint row = (by * 4 + dy) * CX + bx * 4;
        for (uint dx = 0; dx < 4; dx++) {
            uint idx = row + dx;
            float4 c = cells[CELLS + 1 + idx];
            if (c.w > 0.0 && all(isfinite(c))) {
                float u = log2(max(c.z, 1e-4));
                if (n == 0.0) u0 = u;
                float du0 = u - u0;
                u_min = min(u_min, u);
                u_max = max(u_max, u);
                du_sum += du0;
                du2_sum += du0 * du0;
                float3 L = max(cells[idx].rgb, 0.0);
                L = any(isnan(L)) || any(isinf(L)) ? 0.0 : L;
                luma_sum += dot(L, LUMA);
                n += 1.0;
            }
        }
    }
    if (n == 0.0) {
        cells[COARSE_NEAR_L + b] = float4(0.0, 0.0, 0.0, 1.0);
        cells[COARSE_NEAR_P + b] = 0.0;
        cells[COARSE_FAR_L + b]  = 0.0;
        cells[COARSE_FAR_P + b]  = 0.0;
        return;
    }

    float mean_du = du_sum / n;
    float u_mean = u0 + mean_du;
    float u_sd = sqrt(max(du2_sum / n - mean_du * mean_du, 0.0));
    float half_w = clamp(0.25 * u_sd, 0.04, 0.35);
    float du = u_max - u_min;
    float bright_t = 1.0 - smoothstep(COARSE_BRIGHT_LO, COARSE_SPLIT_LO, du);
    float split_t  = smoothstep(COARSE_SPLIT_LO, COARSE_SPLIT_HI, du);
    float l_ref = max(luma_sum / n, 1e-3);

    float w_n = 0.0, w_f = 0.0;
    float3 L_n = 0.0, p_n = 0.0, L_f = 0.0, p_f = 0.0;
    for (uint dy = 0; dy < 4; dy++) {
        uint row = (by * 4 + dy) * CX + bx * 4;
        for (uint dx = 0; dx < 4; dx++) {
            uint idx = row + dx;
            float4 c = cells[CELLS + 1 + idx];
            if (!(c.w > 0.0 && all(isfinite(c)))) continue;
            float w = c.w;
            float3 L = max(cells[idx].rgb, 0.0);
            L = any(isnan(L)) || any(isinf(L)) ? 0.0 : L;
            float u = log2(max(c.z, 1e-4));
            float raw_depth_f = smoothstep(u_mean - half_w, u_mean + half_w, u);
            float raw_bright  = smoothstep(COARSE_LUMA_LO * l_ref, COARSE_LUMA_HI * l_ref, dot(L, LUMA));
            float f = bright_t * raw_bright + split_t * raw_depth_f;
            float wn = (1.0 - f) * w;
            float wf = f * w;
            w_n += wn; L_n += wn * L; p_n += wn * c.xyz;
            w_f += wf; L_f += wf * L; p_f += wf * c.xyz;
        }
    }
    cells[COARSE_NEAR_L + b] = float4(w_n > 0.0 ? L_n / w_n : 0.0, 1.0);
    cells[COARSE_NEAR_P + b] = float4(w_n > 0.0 ? p_n / w_n : 0.0, w_n);
    cells[COARSE_FAR_L + b]  = float4(w_f > 0.0 ? L_f / w_f : 0.0, w_f > 0.0 ? 1.0 : 0.0);
    cells[COARSE_FAR_P + b]  = float4(w_f > 0.0 ? p_f / w_f : 0.0, w_f);
}

// Coalesced `place`: one group per cell (`[64, 36, 1]`), 75 threads per cell (`[75, 1, 1]`), writing `cells[DEPTHS + cell * 75 + i]`
// contiguously with 16-byte stride and keeping all 15x15 depth loads of the cell inside L1. Output is bit-identical to `place`.
[RootSignature(RS_QUICK)]
[numthreads(75, 1, 1)]
void place_hier(uint3 group : SV_GroupID, uint one : SV_GroupIndex) {
    if (all(group.xy == 0) && one == 0) points[MORE] = 0;
    float2 size = float2(width, height);
    uint cell = group.y * CX + group.x;
    uint2 first = uint2(one / 3 % 5 * 3, one / 15 * 3 + one % 3);
    float3 d;
    for (uint j = 0; j < 3; j++) {
        float2 in_cell = (float2(first.x + j, first.y) + 0.5) / 15.0;
        int2 q = int2((float2(group.xy) + in_cell) * size / float2(CX, CY));
        d[j] = depth.Load(int3(clamp(q, int2(0, 0), int2(size) - 1), 0));
    }
    cells[DEPTHS + cell * 75 + one] = float4(max(max(d, 1e-7) / near, 0.001), 0.0);
}

void load_coarse(uint tid) {
    for (uint i = tid; i < COARSE; i += WAVE * SLICES) {
        c_near_l[i] = cells[COARSE_NEAR_L + i];
        c_near_p[i] = cells[COARSE_NEAR_P + i];
        c_far_l[i]  = cells[COARSE_FAR_L + i];
        c_far_p[i]  = cells[COARSE_FAR_P + i];
    }
}

void add_cell(float3 p, float r2, float4 c, float3 L, float scale,
              inout float4 red, inout float4 green, inout float4 blue, inout float4 whole) {
    float3 d = c.xyz - p;
    float dd = dot(d, d);
    float w = c.w * scale * rcp(dd + r2);
    float4 dir = w * float4(d * rsqrt(dd + 0.25 * r2), 1.0);
    whole += dir;
    red += L.r * dir;
    green += L.g * dir;
    blue += L.b * dir;
}

// Smooth C1 blend weight in [0, 1]: 1 inside the central block and up to distance 1.0, smoothly falling to 0 at distance 1.5 (the 3x3 edge).
float fine_weight(int bx, int by, float2 g) {
    float dist = max(abs(float(bx) - g.x), abs(float(by) - g.y));
    return smoothstep(1.5, 1.0, dist);
}

// Coarse sum for one slice (36 of 144 blocks), reading from groupshared.
void add_coarse_slice(float3 p, float r2, float2 g, uint slice,
                      inout float4 red, inout float4 green, inout float4 blue, inout float4 whole) {
    uint first = slice * (COARSE / SLICES);
    for (uint k = 0; k < (COARSE / SLICES); k++) {
        uint b = first + k;
        int bx = int(b % CCX);
        int by = int(b / CCX);
        float cw = 1.0 - fine_weight(bx, by, g);
        if (WaveActiveAnyTrue(cw > 0.0)) {
            float4 cn = c_near_p[b];
            if (cn.w > 0.0) add_cell(p, r2, cn, c_near_l[b].rgb, cw, red, green, blue, whole);
            float4 cf = c_far_p[b];
            if (cf.w > 0.0) add_cell(p, r2, cf, c_far_l[b].rgb, cw, red, green, blue, whole);
        }
    }
}

// Base points (`gather_hier`, `gather_hier_half`): all 32 lanes of a slice lie on a contiguous horizontal strip, so the union of their 3x3
// fine windows is wave-uniform (<= 6x3 blocks) and reads fine cells via CBV broadcast (`lights` / `mean_and_places`).
void hier_sums_uniform(float3 p, float2 g, uint slice, inout float4 red, inout float4 green, inout float4 blue, inout float4 whole) {
    {
        float r2 = 0.25 + 0.0025 * p.z * p.z;
        add_coarse_slice(p, r2, g, slice, red, green, blue, whole);
        int bx0 = max(0, int(floor(WaveActiveMin(g.x) - 1.5)) + 1);
        int bx1 = min(CCX - 1, int(ceil(WaveActiveMax(g.x) + 1.5)) - 1);
        int by0 = max(0, int(floor(WaveActiveMin(g.y) - 1.5)) + 1);
        int by1 = min(CCY - 1, int(ceil(WaveActiveMax(g.y) + 1.5)) - 1);
        for (int by = by0; by <= by1; by++) {
            uint fy = uint(by * 4) + slice;
            for (int bx = bx0; bx <= bx1; bx++) {
                float fw = fine_weight(bx, by, g);
                if (!WaveActiveAnyTrue(fw > 0.0)) continue;
                uint row = fy * CX + uint(bx * 4);
                [unroll] for (uint dx = 0; dx < 4; dx++) {
                    uint idx = row + dx;
                    add_cell(p, r2, mean_and_places[idx + 1], lights[idx].rgb, fw, red, green, blue, whole);
                }
            }
        }
    }
}

void hier_slice_uniform(float3 p, float2 g, uint2 part, bool wanted) {
    float4 red = 0, green = 0, blue = 0, whole = 0;
    if (wanted) {
        // (As in `slice_of`: two calls, so that the number is seen to be the same for all threads that go in step.)
        if (WaveActiveAllEqual(part.y)) hier_sums_uniform(p, g, WaveReadLaneFirst(part.y), red, green, blue, whole);
        else hier_sums_uniform(p, g, part.y, red, green, blue, whole);
    }
    uint one = part.y * WAVE + part.x;
    found_red[one] = red;
    found_green[one] = green;
    found_blue[one] = blue;
    found_all[one] = whole;
}

// Extra-depth points (`gather_hier_more`): lanes hold scattered screen positions, so each lane loops only over its own 3x3 fine blocks
// and reads fine cells from `cells` (L1D data cache, avoiding NVIDIA's 32-way LDC constant-buffer waterfall).
void hier_slice_more(float3 p, float2 size, uint2 part, bool wanted) {
    float4 red = 0, green = 0, blue = 0, whole = 0;
    if (wanted) {
        float r2 = 0.25 + 0.0025 * p.z * p.z;
        float inv_yz = rcp(max(tan_y * p.z, 1e-6));
        float2 ndc = float2(p.x * inv_yz * (size.y / size.x), -p.y * inv_yz);
        float2 g = saturate(ndc * 0.5 + 0.5) * float2(CCX, CCY) - 0.5;
        uint slice = WaveActiveAllEqual(part.y) ? WaveReadLaneFirst(part.y) : part.y;
        add_coarse_slice(p, r2, g, slice, red, green, blue, whole);
        int bx0 = max(0, int(floor(g.x - 1.5)) + 1);
        int bx1 = min(CCX - 1, int(ceil(g.x + 1.5)) - 1);
        int by0 = max(0, int(floor(g.y - 1.5)) + 1);
        int by1 = min(CCY - 1, int(ceil(g.y + 1.5)) - 1);
        for (int by = by0; by <= by1; by++) {
            uint fy = uint(by * 4) + slice;
            for (int bx = bx0; bx <= bx1; bx++) {
                float fw = fine_weight(bx, by, g);
                if (fw <= 0.0) continue;
                uint row = fy * CX + uint(bx * 4);
                [unroll] for (uint dx = 0; dx < 4; dx++) {
                    uint idx = row + dx;
                    add_cell(p, r2, cells[CELLS + 1 + idx], cells[idx].rgb, fw, red, green, blue, whole);
                }
            }
        }
    }
    uint one = part.y * WAVE + part.x;
    found_red[one] = red;
    found_green[one] = green;
    found_blue[one] = blue;
    found_all[one] = whole;
}

float3 tile_seen(uint2 at, uint i, float2 size) {
    float2 in_tile = (float2(i % 6, i / 6) + 0.5) / 6.0;
    return seen(int2((float2(at) + in_tile) * size / float2(PX, PY)), size);
}

// Lean `others_at`: replaces the 126-register local arrays (`float before[18]; float3 tile[36]`) with `tile_zs` in groupshared,
// splits the 36 depth loads across all 4 slices (9 per thread), recomputes `seen` only for the 0..3 winning surfaces, and
// wave-aggregates `InterlockedAdd(MORE * 16)` to at most one atomic per warp.
void others_at_lean(uint2 at, float3 p, float2 size, uint point_at, uint2 part, bool ready) {
    uint base = part.x * 37;
    if (ready) {
        for (uint k = 0; k < 9; k++) {
            uint i = part.y * 9 + k;
            tile_zs[base + i] = tile_seen(at, i, size).z;
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (!ready || part.y != 0) return;

    float nearest_z = p.z, farthest_z = p.z, bend = 0.0;
    uint nearest_i = 36, farthest_i = 36;
    for (uint i = 0; i < 36; i++) {
        float z = tile_zs[base + i];
        if (z < nearest_z) { nearest_z = z; nearest_i = i; }
        if (z > farthest_z) { farthest_z = z; farthest_i = i; }
        if (i >= 18) {
            float d0 = p.z * rcp(tile_zs[base + (35 - i)]);
            float d1 = p.z * rcp(z);
            bend = max(bend, abs(d0 + d1 - 2.0));
        }
    }
    float apart = bend > 0.03 ? 1.02 : 1.1;
    float3 others = float3(nearest_z * apart < p.z ? nearest_z : 0.0, farthest_z > p.z * apart ? farthest_z : 0.0, 0.0);
    float most_apart = apart;
    uint between_i = 36;
    for (uint j = 0; j < 36; j++) {
        float z = tile_zs[base + j];
        float off = min(max(z, p.z) * rcp(min(z, p.z)), min(z * rcp(nearest_z), farthest_z * rcp(z)));
        if (off > most_apart) {
            most_apart = off;
            between_i = j;
            others.z = z;
        }
    }
    uint need = uint(others.x > 0.0) + uint(others.y > 0.0) + uint(others.z > 0.0);
    uint wave_total = WaveActiveSum(need);
    uint wave_base = 0;
    if (WaveIsFirstLane() && wave_total > 0) raw_points.InterlockedAdd(MORE * 16, wave_total, wave_base);
    uint slot = WaveReadLaneFirst(wave_base) + WavePrefixSum(need);
    if (others.x > 0.0) {
        raw_points.Store4((MORE + 1 + slot) * 16, uint4(asuint(tile_seen(at, nearest_i, size)), OTHERS + point_at * 3));
        slot++;
    }
    if (others.y > 0.0) {
        raw_points.Store4((MORE + 1 + slot) * 16, uint4(asuint(tile_seen(at, farthest_i, size)), OTHERS + (PX * PY + point_at) * 3));
        slot++;
    }
    if (others.z > 0.0) {
        raw_points.Store4((MORE + 1 + slot) * 16, uint4(asuint(tile_seen(at, between_i, size)), OTHERS + (2 * PX * PY + point_at) * 3));
    }
    put(OTHER_Z + point_at, float4(p.z, others));
    if (point_at == 0) put(POINTS_READY, float4(1, 0, 0, 0));
}

void gather_hier_slices(uint2 at, uint2 part) {
    load_coarse(part.y * WAVE + part.x);
    GroupMemoryBarrierWithGroupSync();
    bool ready = mean_and_places[0].a != 0.0;
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at) + 0.5) * size / float2(PX, PY)), size);
    float2 g = (float2(at) + 0.5) / float2(PX, PY) * float2(CCX, CCY) - 0.5;
    hier_slice_uniform(p, g, part, ready);
    GroupMemoryBarrierWithGroupSync();
    uint point_at = at.y * PX + at.x;
    if (ready && part.y == 0) put_together(part.x, point_at * 3);
    others_at_lean(at, p, size, point_at, part, ready);
}

[RootSignature(RS_QUICK)]
[numthreads(WAVE, SLICES, 1)]
void gather_hier(uint3 group : SV_GroupID, uint3 part : SV_GroupThreadID) {
    gather_hier_slices(uint2(group.x * WAVE + part.x, group.y), part.xy);
}

[RootSignature(RS_QUICK)]
[numthreads(WAVE, SLICES, 1)]
void gather_hier_half(uint3 group : SV_GroupID, uint3 part : SV_GroupThreadID) {
    uint x = group.x * WAVE + part.x;
    gather_hier_slices(uint2(x, group.y * 2 + ((x + ((count & OTHER_HALF) != 0 ? 1 : 0)) & 1)), part.xy);
}

[RootSignature(RS_QUICK)]
[numthreads(WAVE, SLICES, 1)]
void gather_hier_more(uint3 group : SV_GroupID, uint3 part : SV_GroupThreadID) {
    uint listed_n = raw_points.Load(MORE * 16);
    uint first_i = group.z * PX * PY + group.x * WAVE;
    if (first_i >= listed_n) return;
    load_coarse(part.y * WAVE + part.x);
    GroupMemoryBarrierWithGroupSync();
    uint i = first_i + part.x;
    bool listed = i < listed_n;
    uint4 one = 0;
    if (listed) one = raw_points.Load4((MORE + 1 + i) * 16);
    hier_slice_more(asfloat(one.xyz), float2(width, height), part.xy, listed);
    GroupMemoryBarrierWithGroupSync();
    if (listed && part.y == 0) put_together(part.x, one.w);
}
