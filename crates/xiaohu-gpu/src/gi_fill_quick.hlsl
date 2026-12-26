// The quick set of the passes in gi_fill.rs (XIAOHU_GI_FILL_FAST): the same sums over the same pixels in the same order
// as SMOOTH_SOURCE with SMOOTH_PACKED_SOURCE (fill_both) and DESPECKLE_SOURCE (despeckle), with less of the card's time:
// - 16 x 16 pixels share one surround, read only as far as the sums reach (1.6 to 1.9 reads a pixel, not 4);
// - the sums' loops are written out, with no branch in them: a pixel that does not count has weight zero;
// - the diffuse and the specular light go through in one dispatch, with one read of the depth and one wait.
// The sources these replace write into the image they read: a pixel at a group's edge sees its neighbour in the next
// group before or after that one is written, as it happens. Four of their groups in one is one of those orders.
//
// Set ahead of this text by gi_fill.rs: RS, REACH (how many pixels the sums go out), and DESPECKLE for that pass. The
// check beside it sets APART, which reads from images of their own, so that no order is left open.
//
// SKIP (XIAOHU_GI_FILL_SKIP): the same bits again for less.
// - The fill leaves a pixel out ahead of its sums where they cannot change it: the least and the most light on any
//   surface are kept for each 4 x 4 pixels of the surround, and the pixel's mean lies between those of the blocks its
//   sums reach. The bounds are held a little closer than the rule's own, by far more than the sums can round. The card
//   saves something only where all 32 threads of a wave leave, so a wave is 8 x 4 pixels then, not two rows.
// - The speck removal asks once a neighbour whether it counts, not three times. (The bounds would let only a ninth of
//   its waves go: on recorded frames nearly every surface has a pixel a tenth darker than its brightest neighbour.)

#define SIDE (16 + 2 * REACH)
#define CELLS (SIDE * SIDE)

// `level`: the empty neighbours that make a place sparse (fill_both), or 1 for strong (despeckle).
// `steps_a`, `steps_b`: 1, 2, 3, 4 and 5, 6, 7, 8. The weights are divided here from numbers the compiler does not know,
// as the plain set's are: one it knew would be divided on the processor, and could end in another last bit.
cbuffer Params : register(b0) { uint width; uint height; uint level; uint unused; uint4 steps_a; uint4 steps_b; };
RWTexture2D<float3> light : register(u0);
#ifndef DESPECKLE
RWTexture2D<uint> packed : register(u1);
#endif
Texture2D<float> depth : register(t0);
#ifdef APART
RWTexture2D<float3> light_in : register(u2);
#ifndef DESPECKLE
RWTexture2D<uint> packed_in : register(u3);
#endif
#else
#define light_in light
#ifndef DESPECKLE
#define packed_in packed
#endif
#endif

// The light, and the depth in w.
groupshared float4 cells[CELLS];

bool inside(int2 q) {
    return q.x >= 0 && q.y >= 0 && q.x < int(width) && q.y < int(height);
}

#ifndef DESPECKLE

groupshared float3 shine[CELLS];

float3 unpack(uint v) {
    float s = exp2(float(int(v >> 27) - 24));
    return float3(float(v & 511u), float((v >> 9) & 511u), float((v >> 18) & 511u)) * s;
}
uint pack(float3 c) {
    c = max(c, 0.0);
    float peak = max(c.r, max(c.g, c.b));
    if (peak <= 0.0) return 0u;
    int exponent = max(-16, int(floor(log2(peak)))) + 1;
    float scale = exp2(float(exponent - 9));
    uint3 m = uint3(floor(c / scale + 0.5));
    if (max(m.r, max(m.g, m.b)) > 511u) { exponent++; scale *= 2.0; m = uint3(floor(c / scale + 0.5)); }
    exponent = min(exponent, 16);
    m = min(m, 511u);
    return (uint(exponent + 15) << 27) | m.r | (m.g << 9) | (m.b << 18);
}

// Whether a pixel of light `c` takes the mean around it, and that mean. (An empty neighbour adds nothing to `sum`, so
// it is the sum of the lit ones as well.)
bool settle(float3 c, float3 sum, float w_all, float w_lit, uint lit, uint empty, out float3 mean_all) {
    mean_all = sum / w_all;
    float3 mean_lit = sum / w_lit;
    float lum_c = dot(c, float3(0.2126, 0.7152, 0.0722));
    float lum_m = dot(mean_lit, float3(0.2126, 0.7152, 0.0722));
    bool speck = lum_c < 0.25 * lum_m || lum_c > 4.0 * lum_m;
    return lit >= 3 && (level == 0 || empty >= level || speck);
}

#ifdef SKIP
// Blocks of 4 x 4 a side of the surround, and how many of them, from a pixel's own on, its sums reach into.
#define BLOCKS ((SIDE + 3) / 4)
#define SPAN ((2 * REACH + 3) / 4 + 1)
// The least and the most light, then of the specular. Of a block with nothing on a surface: NOTHING and 0.
#define NOTHING 1e30
groupshared float4 bounds[BLOCKS * BLOCKS];

// A wave's 32 threads on 8 x 4 pixels.
uint2 in_group(uint index) { return uint2((index & 7) | ((index >> 2) & 8), ((index >> 3) & 3) | ((index >> 4) & 12)); }

// The bounds round the pixel at `lt`: what its sums can meet, and up to three pixels more.
float4 bounds_at(uint2 lt) {
    uint first = (lt.y / 4) * BLOCKS + lt.x / 4;
    float4 found = float4(NOTHING, 0.0, NOTHING, 0.0);
    [unroll] for (uint y = 0; y < SPAN; y++) {
        [unroll] for (uint x = 0; x < SPAN; x++) {
            float4 b = bounds[first + y * BLOCKS + x];
            found.xz = min(found.xz, b.xz);
            found.yw = max(found.yw, b.yw);
        }
    }
    return found;
}

static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

// The bounds of block `index`. An empty pixel on a surface makes the least 0.
void bound(uint index) {
    uint corner = (index / BLOCKS) * 4 * SIDE + (index % BLOCKS) * 4;
    float4 found = float4(NOTHING, 0.0, NOTHING, 0.0);
    [unroll] for (uint y = 0; y < 4; y++) {
        [unroll] for (uint x = 0; x < 4; x++) {
            float4 cell = cells[corner + y * SIDE + x];
            float2 lum = float2(dot(cell.rgb, LUMA), dot(shine[corner + y * SIDE + x], LUMA));
            bool surface = cell.w != 0.0 && cell.w != -1.0;
            found.xz = min(found.xz, surface ? lum : NOTHING);
            found.yw = max(found.yw, surface ? lum : 0.0);
        }
    }
    bounds[index] = found;
}

// Whether light `lum` stays as it is among `least` to `most`: nothing is lit there (`settle`'s `lit`), or nothing is
// empty and no mean of it is four times away.
bool settled(float lum, float least, float most) {
    return most == 0.0 || (lum * 3.9 >= most && lum <= 3.9 * least);
}
#endif

[RootSignature(RS)]
[numthreads(16, 16, 1)]
void fill_both(uint3 group : SV_GroupID, uint3 lt : SV_GroupThreadID, uint index : SV_GroupIndex, uint3 at : SV_DispatchThreadID) {
#ifdef SKIP
    lt.xy = in_group(index);
    at.xy = group.xy * 16 + lt.xy;
#endif
    int2 base = int2(group.xy) * 16 - REACH;
    for (uint i = index; i < CELLS; i += 256) {
        int2 q = base + int2(i % SIDE, i / SIDE);
        // Outside the image the depth is -1: further from any surface's than the sums take.
        float4 cell = float4(0.0, 0.0, 0.0, -1.0);
        float3 s = 0.0;
        if (inside(q)) {
            float3 v = light_in[uint2(q)];
            if (!all(v == v) || any(v >= 65000.0)) v = 0.0;
            s = unpack(packed_in[uint2(q)]);
            if (!all(s == s) || any(s >= 65000.0)) s = 0.0;
            cell = float4(v, depth.Load(int3(q, 0)));
        }
        cells[i] = cell;
        shine[i] = s;
    }
    GroupMemoryBarrierWithGroupSync();
#ifdef SKIP
    if (index < BLOCKS * BLOCKS) bound(index);
    GroupMemoryBarrierWithGroupSync();
#endif
    if (at.x >= width || at.y >= height) return;
    int centre = (int(lt.y) + REACH) * SIDE + int(lt.x) + REACH;
    float4 own = cells[centre];
    float dc = own.w;
    if (dc == 0.0) return;
#ifdef SKIP
    // (With `level` 0 every pixel is smoothed.)
    float4 round_it = bounds_at(lt.xy);
    if (level != 0 && settled(dot(own.rgb, LUMA), round_it.x, round_it.y)
        && settled(dot(shine[centre], LUMA), round_it.z, round_it.w)) return;
#endif
    float4 near_by = 1.0 / (1.0 + float4(steps_a));
    float weights[5] = { 1.0, near_by.x, near_by.y, near_by.z, near_by.w };
    float3 sum = 0.0;
    float3 shine_sum = 0.0;
    float w_all = 0.0;
    float w_lit = 0.0;
    float w_shine = 0.0;
    uint3 count = 0; // on this surface, of them with light, of them with specular light
    [unroll] for (int dy = -REACH; dy <= REACH; dy++) {
        [unroll] for (int dx = -REACH; dx <= REACH; dx++) {
            int there = centre + dy * SIDE + dx;
            float4 cell = cells[there];
            float3 s = shine[there];
            bool other = abs(cell.w - dc) > 0.05 * dc;
            float w = other ? 0.0 : weights[abs(dx) + abs(dy)];
            bool lit = any(cell.rgb != 0.0);
            bool shines = any(s != 0.0);
            sum += cell.rgb * w;
            shine_sum += s * w;
            w_all += w;
            w_lit += lit ? w : 0.0;
            w_shine += shines ? w : 0.0;
            count += other ? uint3(0, 0, 0) : uint3(1, lit ? 1 : 0, shines ? 1 : 0);
        }
    }
    float3 mean;
    if (settle(own.rgb, sum, w_all, w_lit, count.y, count.x - count.y, mean)) light[at.xy] = mean;
    if (settle(shine[centre], shine_sum, w_all, w_shine, count.z, count.x - count.z, mean)) packed[at.xy] = pack(mean);
}

#else

groupshared float lums[CELLS];

[RootSignature(RS)]
[numthreads(16, 16, 1)]
void despeckle(uint3 group : SV_GroupID, uint3 lt : SV_GroupThreadID, uint index : SV_GroupIndex, uint3 at : SV_DispatchThreadID) {
    int2 base = int2(group.xy) * 16 - REACH;
    for (uint i = index; i < CELLS; i += 256) {
        int2 q = base + int2(i % SIDE, i / SIDE);
        float4 cell = 0.0;
        if (inside(q)) {
            float3 v = light_in[uint2(q)];
            if (!all(v == v) || any(v >= 65000.0) || any(v < 0.0)) v = 0.0;
            cell = float4(v, depth.Load(int3(q, 0)));
        }
        lums[i] = dot(cell.rgb, float3(0.2126, 0.7152, 0.0722));
#ifdef SKIP
        // What never counts is given a depth no surface is near, so that the sums have one thing to ask, not three.
        if (cell.w == 0.0 || lums[i] <= 0.0) cell.w = -1.0;
#endif
        cells[i] = cell;
    }
    GroupMemoryBarrierWithGroupSync();
    if (at.x >= width || at.y >= height) return;
    int centre = (int(lt.y) + REACH) * SIDE + int(lt.x) + REACH;
    float4 own = cells[centre];
    float dc = own.w;
    float lc = lums[centre];
#ifdef SKIP
    if (dc == -1.0) return;
#else
    if (dc == 0.0 || lc <= 0.0) return;
#endif
    float4 near_by = 1.0 / (1.0 + float4(steps_a));
    float4 far_off = 1.0 / (1.0 + float4(steps_b));
    float weights[7] = { 1.0, near_by.x, near_by.y, near_by.z, near_by.w, far_off.x, far_off.y };
    float3 sum = 0.0;
    float wsum = 0.0;
    float lsum = 0.0;
    uint lit = 0;
    [unroll] for (int dy = -REACH; dy <= REACH; dy++) {
        [unroll] for (int dx = -REACH; dx <= REACH; dx++) {
            if (dx != 0 || dy != 0) {
                int there = centre + dy * SIDE + dx;
                float4 cell = cells[there];
                float lq = lums[there];
#ifdef SKIP
                bool other = abs(cell.w - dc) > 0.05 * dc;
#else
                bool other = cell.w == 0.0 || lq <= 0.0 || abs(cell.w - dc) > 0.05 * dc;
#endif
                float w = other ? 0.0 : weights[abs(dx) + abs(dy)];
                sum += cell.rgb * w;
                lsum += lq * w;
                wsum += w;
                lit += other ? 0 : 1;
            }
        }
    }
    if (lit < 6) return;
    float lm = lsum / wsum;
    float3 mean = sum / wsum;
    float dark = level != 0 ? 0.6 : 0.5;
    float bright = level != 0 ? 2.0 : 2.5;
    float soft = level != 0 ? 0.9 : 0.8;
    float pull = level != 0 ? 0.75 : 0.5;
    if (lc < dark * lm) {
        // The dark half of a checkerboard: all four diagonals dark as well.
        float4 diagonal = float4(lums[centre - SIDE - 1], lums[centre - SIDE + 1], lums[centre + SIDE - 1], lums[centre + SIDE + 1]);
        float4 beside = float4(lums[centre - SIDE], lums[centre + SIDE], lums[centre - 1], lums[centre + 1]);
        if (all(diagonal < dark * lm) && all(beside >= dark * lm)) return;
        light[at.xy] = mean;
    } else if (lc > bright * lm) {
        light[at.xy] = mean;
    } else if (lc < soft * lm) {
        light[at.xy] = lerp(own.rgb, mean, pull);
    }
}

#endif
