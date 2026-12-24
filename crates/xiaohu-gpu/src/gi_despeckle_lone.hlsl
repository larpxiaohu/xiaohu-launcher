// The speck removal of gi_fill.rs in mode 3 (XIAOHU_GI_DESPECKLE=3): DESPECKLE_SOURCE in its strong form, but for one
// hot ray among dark ones.
//
// The image is the reflections' as the title's filters leave it: one ray for two by two pixels, the same colour in all
// four. The strong form takes a pixel's own three siblings for neighbours and a plain mean of the rest. A ray of 64 on
// paint at 0.5 then becomes a spot of 8 that is eight pixels wide: the four are lowered to a mean they are part of, and
// the dark pixels around, far below the same mean, are raised to it. Here
// - a pixel's own two by two are not its neighbours;
// - where few of the neighbours are far brighter than the usual one (the mean of the logarithms), those count twice the
//   usual at most. Where many are, it is a mix or an edge, and the plain mean stays. No more of them than one ray's
//   four are few whatever their share: on smooth paint up to every other two by two has no ray and is empty, and one
//   ray is then a fifth of what is left.
//
// Set ahead of this text by gi_fill.rs: RS.

#define REACH 3
#define SIDE (16 + 2 * REACH)
#define CELLS (SIDE * SIDE)

cbuffer Params : register(b0) { uint width; uint height; };
RWTexture2D<float3> light : register(u0);
Texture2D<float> depth : register(t0);
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

groupshared float4 cells[CELLS]; // the light, the depth in w
groupshared float2 lums[CELLS];  // its brightness, and the logarithm of that

// How much the pixel `away` counts around the one at `here`, whose cell is `centre` and whose depth is `own`: 0 if it
// is empty, of another surface or of the same ray.
float share_of(int centre, int2 here, int2 away, float own) {
    int there = centre + away.y * SIDE + away.x;
    float beside = cells[there].w;
    bool same_ray = all(((here + away) >> 1) == (here >> 1));
    bool counts = !same_ray && beside != 0.0 && lums[there].x > 0.0 && abs(beside - own) <= 0.05 * own;
    return counts ? 1.0 / (1.0 + float(abs(away.x) + abs(away.y))) : 0.0;
}

[RootSignature(RS)]
[numthreads(16, 16, 1)]
void despeckle(uint3 group : SV_GroupID, uint3 lt : SV_GroupThreadID, uint index : SV_GroupIndex, uint3 at : SV_DispatchThreadID) {
    int2 base = int2(group.xy) * 16 - REACH;
    for (uint i = index; i < CELLS; i += 256) {
        int2 q = base + int2(i % SIDE, i / SIDE);
        float4 cell = 0.0;
        if (q.x >= 0 && q.y >= 0 && q.x < int(width) && q.y < int(height)) {
            float3 v = light[uint2(q)];
            if (!all(v == v) || any(v >= 65000.0) || any(v < 0.0)) v = 0.0;
            cell = float4(v, depth.Load(int3(q, 0)));
        }
        float l = dot(cell.rgb, LUMA);
        cells[i] = cell;
        lums[i] = float2(l, log2(max(l, 1e-6)));
    }
    GroupMemoryBarrierWithGroupSync();
    if (at.x >= width || at.y >= height) return;
    int centre = (int(lt.y) + REACH) * SIDE + int(lt.x) + REACH;
    int2 here = int2(at.xy);
    float dc = cells[centre].w;
    float lc = lums[centre].x;
    if (dc == 0.0 || lc <= 0.0) return;

    float logs = 0.0;
    float wsum = 0.0;
    uint lit = 0;
    for (int ay = -REACH; ay <= REACH; ay++) {
        for (int ax = -REACH; ax <= REACH; ax++) {
            float w = share_of(centre, here, int2(ax, ay), dc);
            logs += lums[centre + ay * SIDE + ax].y * w;
            wsum += w;
            lit += w > 0.0 ? 1u : 0u;
        }
    }
    if (lit < 6) return;
    float usual = exp2(logs / wsum);

    float3 sum = 0.0;
    float3 held = 0.0;
    float hot = 0.0;
    uint hot_pixels = 0;
    for (int by = -REACH; by <= REACH; by++) {
        for (int bx = -REACH; bx <= REACH; bx++) {
            int there = centre + by * SIDE + bx;
            float w = share_of(centre, here, int2(bx, by), dc);
            float lq = lums[there].x;
            sum += cells[there].rgb * w;
            held += cells[there].rgb * (w * min(1.0, 2.0 * usual / max(lq, 1e-6)));
            bool far_brighter = w > 0.0 && lq > 4.0 * usual;
            hot += far_brighter ? w : 0.0;
            hot_pixels += far_brighter ? 1u : 0u;
        }
    }
    float lone = hot_pixels <= 4 ? 1.0 : 1.0 - smoothstep(0.15, 0.3, hot / wsum);
    float3 mean = lerp(sum, held, lone) / wsum;
    float lm = dot(mean, LUMA);

    // From here on as the strong form.
    float dark = 0.6 * lm;
    if (lc < dark) {
        // The dark half of a checkerboard: all four diagonals dark as well.
        float4 diagonal = float4(lums[centre - SIDE - 1].x, lums[centre - SIDE + 1].x, lums[centre + SIDE - 1].x, lums[centre + SIDE + 1].x);
        float4 beside = float4(lums[centre - SIDE].x, lums[centre + SIDE].x, lums[centre - 1].x, lums[centre + 1].x);
        if (all(diagonal < dark) && all(beside >= dark)) return;
        light[at.xy] = mean;
    } else if (lc > 2.0 * lm) {
        light[at.xy] = mean;
    } else if (lc < 0.9 * lm) {
        light[at.xy] = lerp(cells[centre].rgb, mean, 0.75);
    }
}
